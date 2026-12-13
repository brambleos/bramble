#!/usr/bin/env python3
import hashlib
import http.server
import importlib.util
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pkgapp = load("pkgapp", "pkgapp-test.py")
repo = pkgapp.repo
pkgapp.TIMEOUT = 2400

PACKAGES = ["webkit-libs", "icu", "wpewebkit", "web-fonts", "cog-libs", "cog", "browser"]
NEEDS = ["cog-libs", "wpewebkit", "webkit-libs", "icu", "web-fonts"]
OLD = "0.18.5"
INFO = os.path.join(HERE, "..", "sdk", "package-info.txt")
SUMMARIES = dict(line.rstrip("\n").split(" ", 1) for line in open(os.path.join(HERE, "..", "sdk", "packages.txt")) if line.split(" ", 1)[0] in PACKAGES)
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", ":": "shift-semicolon", "=": "equal", "?": "shift-slash", "_": "shift-minus", "&": "shift-7"}
RED, TEAL, ORANGE, NAVY, PURPLE = (0xE6, 0x39, 0x46), (0x2A, 0x9D, 0x8F), (0xF4, 0xA2, 0x61), (0x26, 0x46, 0x53), (0x7B, 0x2C, 0xBF)
LOCAL = "file:///System/Library/Documents/browser-test.html"
START = 2048
CARD = 2 << 30
WARNING = rb"[^\r\n]*Failed to connect to display of type[^\r\n]*"
WINDOW = rb"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)"
BUFFER = rb"wayland: client \d+ window (\d+) buffer (\d+)x(\d+) in (\d+)x(\d+) at scale ([\d.]+)"
SCALED = "file:///System/Library/Documents/browser-scale.html"

PAGE = """<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>{title}</title>
<style>
body {{ margin: 0; background: #ffffff; font-family: sans-serif; color: #444444; }}
.row {{ display: flex; gap: 20px; padding: 60px 20px 20px; }}
.a {{ width: 200px; height: 120px; background: {left}; }}
.b {{ flex: 1; height: 120px; background: {right}; }}
img {{ display: block; margin: 0 20px; width: 128px; height: 64px; }}
#out {{ font-size: 28px; margin: 20px; }}
</style></head>
<body>
<div class="row"><div class="a"></div><div class="b" id="b"></div></div>
<img id="img" src="{image}" alt="pattern">
<p id="out">waiting</p>
<script>
function report() {{
    var b = document.getElementById("b");
    var img = document.getElementById("img");
    var squares = [1, 2, 3, 4].map(function (x) {{ return x * x; }}).reduce(function (s, x) {{ return s + x; }}, 0);
    var v = "b=" + Math.round(b.getBoundingClientRect().width) + "&inner=" + window.innerWidth + "&img=" + img.naturalWidth + "x" + img.naturalHeight + "&sum=" + squares + "&style=" + encodeURIComponent(getComputedStyle(b).backgroundColor);
    document.getElementById("out").textContent = "computed " + v;
    document.title = "{page} computed " + v;
    new Image().src = "{beacon}?page={page}&" + v;
}}
if (document.readyState === "complete") report(); else window.addEventListener("load", report);
</script>
</body></html>
"""

SCALE_PAGE = """<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Scale page</title>
<style>
body {{ margin: 0; background: #ffffff; color: #000000; font: 11px sans-serif; }}
#bar {{ height: 40px; background: {bar}; }}
canvas {{ display: block; margin: 16px; width: 200px; height: 40px; }}
p {{ margin: 4px 16px; }}
</style></head>
<body>
<div id="bar"></div>
<canvas id="c"></canvas>
<p id="out">waiting</p>
<p>Fine print at 11 px: the quick brown fox jumps over the lazy dog, 0123456789. Sphinx of black quartz, judge my vow.</p>
<script>
var n = 0;
function report() {{
    var r = window.devicePixelRatio, c = document.getElementById("c");
    c.width = Math.round(200 * r);
    c.height = Math.round(40 * r);
    var g = c.getContext("2d");
    for (var x = 0; x < c.width; x++) {{
        g.fillStyle = x % 2 ? "#000000" : "{stripe}";
        g.fillRect(x, 0, 1, c.height);
    }}
    var v = "inner=" + window.innerWidth + "&dpr=" + r + "&n=" + n++;
    document.getElementById("out").textContent = v;
    document.title = "Scale " + v;
    new Image().src = "{beacon}?page=scale&" + v;
}}
window.addEventListener("load", report);
window.addEventListener("resize", report);
</script>
</body></html>
"""


def png(path, w, h, left, right):
    raw = b"".join(b"\0" + b"".join(bytes(left if x < w // 2 else right) for x in range(w)) for _ in range(h))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def card(path):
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


class Server:
    def __init__(self, root):
        self.seen = []
        self.beacons = []
        self.lock = threading.Lock()
        outer = self

        class Handler(http.server.SimpleHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def __init__(self, *args, **kwargs):
                super().__init__(*args, directory=root, **kwargs)

            def log_message(self, *args):
                pass

            def do_GET(self):
                with outer.lock:
                    outer.seen.append(self.path)
                url = urllib.parse.urlsplit(self.path)
                if url.path == "/beacon":
                    with outer.lock:
                        outer.beacons.append(dict(urllib.parse.parse_qsl(url.query)))
                    body = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"
                    self.send_response(200)
                    self.send_header("Content-Type", "image/gif")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                super().do_GET()

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def beacon(self, page, g, seconds):
        end = time.time() + seconds
        while time.time() < end:
            with self.lock:
                for b in self.beacons:
                    if b.get("page") == page:
                        return b
            g.pump(None, 0.5)
        raise AssertionError(f"the {page} page did not report its computed values to the host")


def evidence(line):
    print(f"\n== {line}")


def near(a, b, slack=12):
    return all(abs(x - y) <= slack for x, y in zip(a, b))


def find(px, box, color, step=4):
    x0, y0, x1, y1 = box
    hits = [(x, y) for y in range(y0, y1, step) for x in range(x0, x1, step) if near(px(x, y), color)]
    if not hits:
        return None
    xs, ys = [h[0] for h in hits], [h[1] for h in hits]
    return min(xs), min(ys), max(xs), max(ys), len(hits)


def type_text(g, text):
    for c in text:
        g.send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.08)


def quiet(g, since, where):
    bad = re.search(WARNING, g.out[since:])
    assert not bad, f"{where}: {bad.group().decode(errors='replace').strip()}"


def window(g, why, seconds=300):
    end = time.time() + seconds
    while True:
        quiet(g, g.mark, why)
        m = re.search(WINDOW, g.out[g.mark:])
        if m:
            g.mark += m.end()
            return [int(v) for v in m.groups()]
        assert time.time() < end, f"{why}: no window after {seconds} s"
        g.pump(None, 0.5)


def check_page(g, name, box, left, right):
    for _ in range(40):
        px = g.shot(name)
        a, b = find(px, box, left), find(px, box, right)
        o = find(px, box, ORANGE)
        n = find(px, (box[0], o[1], box[2], o[3] + 1), NAVY) if o else None
        if a and b and o and n:
            break
        g.pump(None, 3)
    assert a and b, f"{name}: the two CSS boxes were not drawn ({a}, {b})"
    assert o and n, f"{name}: the PNG image was not drawn ({o}, {n})"
    assert a[2] < b[0], f"{name}: the flex boxes are not side by side ({a}, {b})"
    assert abs(a[1] - b[1]) <= 8, f"{name}: the flex boxes do not line up ({a}, {b})"
    assert o[1] > a[3], f"{name}: the image is not below the boxes ({o}, {a})"
    assert o[2] < n[0] + 8, f"{name}: the image halves are in the wrong order ({o}, {n})"
    return a, b, o, n


def answer(g, command):
    start = len(g.out)
    g.serial(f"{command}; echo out$?end\n")
    g.expect_re(r"out\d+end", f"{command} did not answer")
    rows = g.out[start:g.mark].decode(errors="replace").splitlines()
    return [r for r in rows if command not in r and not re.search(r"out(\d+|\$\?)end", r)]


def processes(g):
    return [r for r in answer(g, "ps aux") if len(r.split()) >= 11]


def named(rows, *names):
    return [r for r in rows if r.split()[-1] in names]


def files_of(data):
    l_at, l_len, d_at = struct.unpack_from("<3I", data, 52)
    out, at = {}, d_at
    for line in data[l_at:l_at + l_len].decode().splitlines():
        _, size, path = line.split(" ", 2)
        out[path] = data[at:at + int(size)]
        at += int(size)
    return out


def old_packages(pkgs, tmp, pack):
    old = os.path.join(tmp, "old")
    libs = files_of(open(os.path.join(pkgs, "cog-libs.pkg"), "rb").read())
    tree = os.path.join(old, "browser")
    put = {"usr/lib/libcogcore.so.9": libs["usr/lib/cog/libcogcore.so.9"], "usr/share/licenses/browser/cog/COPYING": libs["usr/share/licenses/cog-libs/cog/COPYING"]}
    put.update(files_of(open(os.path.join(pkgs, "browser.pkg"), "rb").read()))
    for path, data in put.items():
        full = os.path.join(tree, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "wb") as f:
            f.write(data)
        os.chmod(full, 0o755 if path.startswith("usr/lib/") else 0o644)
    subprocess.run([pack, "--kind", "files", tree, os.path.join(old, "browser.pkg"), "--name", "browser", "--version", OLD, "--depends", "cog,wpewebkit,webkit-libs,icu,web-fonts"], check=True, capture_output=True)
    app = bytearray(open(os.path.join(pkgs, "cog.app"), "rb").read()[:-64])
    was = f"version = {open(os.path.join(pkgs, 'cog.version')).read().strip()}"
    at = app.index(was.encode() + b"\n")
    app[at:at + len(was)] = f"version = {OLD}".ljust(len(was)).encode()
    app += hashlib.sha512(app).digest()
    with open(os.path.join(old, "cog.app"), "wb") as f:
        f.write(app)
    plain = os.path.join(old, "package-info.txt")
    with open(INFO) as src, open(plain, "w") as f:
        for line in src:
            f.write(line if line.startswith("#") else "\t".join(line.rstrip("\n").split("\t")[:3]) + "\n")
    return old, plain


def publisher(pkgs, old, plain, www, key):
    def publish(serial, layout):
        recipes = os.path.join(old, f"recipes-{serial}")
        with open(recipes, "w") as f:
            for p in PACKAGES:
                if layout == "old" and p == "cog-libs":
                    continue
                where, version = (old, OLD) if layout == "old" and p in ("cog", "browser") else (pkgs, open(os.path.join(pkgs, p + ".version")).read().strip())
                f.write(f"{p} {version} {os.path.join(where, p + ('.app' if p == 'cog' else '.pkg'))} {SUMMARIES[p]}\n")
        info = INFO if layout == "new" else plain
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, www, key, str(serial), "--info", info], check=True, capture_output=True)
        evidence(f"repository serial {serial}: {layout} layout{'' if info == INFO else ', no needs listed for apps'}")
    return publish


def pkg(g, command, seconds=1200):
    began = time.time()
    g.serial(f"pkg {command}; echo st=$?\n")
    st = g.expect_re(r"st=(\d+)", f"pkg {command} did not finish", seconds)[0]
    assert st == "0", f"pkg {command} ended with status {st}"
    return time.time() - began


def have(g):
    return dict(r.split()[:2] for r in answer(g, "pkg installed") if len(r.split()) == 2)


def present(g, *paths):
    rows = answer(g, "ls " + " ".join(paths))
    return {p: not any(p in r and ("No such" in r or "not found" in r or "cannot" in r) for r in rows) for p in paths}


def launch(g):
    dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", g.out)[-1].split()]
    g.click(dock[1], dock[-1], 1.0)
    g.expect_re(r"launchpad: (\d+) apps, (\d+) installed", "the Launchpad did not open from the dock")
    tiles = {}
    for part in g.last(r"launchpad: tiles ([^\r\n]*)").split("; "):
        n, at = part.rsplit("@", 1)
        tiles[n] = tuple(int(v) for v in at.split(","))
    assert "Browser" in tiles, f"the Launchpad has no Browser tile: {sorted(tiles)}"
    g.shot("browser-launchpad")
    g.click(*tiles["Browser"], 1.0)
    g.expect("desktop: opening /Packages/cog.app in a terminal", "the Browser tile did not start Cog")
    began = time.time()
    win, fx, fy, fw, fh = window(g, "Cog did not open a window through the Wayland bridge")
    evidence(f"Browser opened from the Launchpad: window {win} {fw}x{fh} after {time.time() - began:.0f} s")
    return win, fx, fy, fw, fh


def browse(g, server, url, full):
    with server.lock:
        server.beacons.clear()
        server.seen.clear()
    idle = answer(g, "free -m")
    win, fx, fy, fw, fh = launch(g)
    g.pump(None, 20)
    g.shot("browser-blank")
    box = (max(fx, 0), max(fy, 0) + 30, min(fx + fw, pkgapp.WIDTH), min(fy + fh, pkgapp.HEIGHT))

    g.click(fx + fw // 2, fy + fh // 2, 1.0)
    g.key("meta_l-l", 2.0)
    type_text(g, LOCAL + "\n")
    began = time.time()
    a, b, o, n = check_page(g, "browser-file", box, RED, TEAL)
    v = server.beacon("file", g, 120)
    evidence(f"file:// page drawn after {time.time() - began:.0f} s: boxes {a[:4]} {b[:4]}, image {o[:4]} {n[:4]}; JS reported {v}")
    assert v.get("sum") == "30", f"the page's JavaScript computed {v.get('sum')}, not 30"
    assert v.get("img") == "128x64", f"the image decoded as {v.get('img')}, not 128x64"
    assert int(v["b"]) == int(v["inner"]) - 260, f"the flex box is {v['b']} px wide in a {v['inner']} px window"
    assert v.get("style") == "rgb(42, 157, 143)", f"getComputedStyle gave {v.get('style')}"

    if full:
        g.key("meta_l-l", 2.0)
        type_text(g, f"{url}web.html\n")
        began = time.time()
        a, b, o, n = check_page(g, "browser-http", box, PURPLE, TEAL)
        v = server.beacon("http", g, 120)
        with server.lock:
            got = list(server.seen)
        assert "/web.html" in got and "/pattern.png" in got, f"the host server saw {got}"
        evidence(f"http:// page from the host drawn after {time.time() - began:.0f} s; JS reported {v}")
        assert v.get("sum") == "30" and v.get("img") == "128x64", f"the http page computed {v}"

        g.key("meta_l-bracket_left", 3.0)
        check_page(g, "browser-back", box, RED, TEAL)
        evidence("Cmd+[ went back to the file:// page")

        rows = named(processes(g), "COMMAND", "cog", "WPEWebProcess", "WPENetworkProcess", "wayland.app")
        assert len(named(rows, "cog")) == 1 and named(rows, "WPENetworkProcess") and named(rows, "WPEWebProcess"), f"Cog and its processes are not all running: {rows}"
        evidence("memory:\n" + "\n".join(rows) + "\nfree -m before the Browser:\n" + "\n".join(idle) + "\nfree -m with the page open:\n" + "\n".join(answer(g, "free -m")))

    close(g)


def close(g):
    g.key("meta_l-w", 3.0)
    end = time.time() + 90
    while True:
        rows = processes(g)
        left = named(rows, "cog", "WPEWebProcess", "WPENetworkProcess")
        if not left:
            break
        assert time.time() < end, f"still running 90 s after Cmd+W: {left}"
        g.pump(None, 5)
    assert named(rows, "wayland.app"), "the Wayland bridge stopped with the Browser"
    evidence("Cmd+W closed the Browser window; Cog, its web process and its network process ended and the bridge kept running")


def reported(g, server, want, seconds=120):
    end = time.time() + seconds
    while True:
        with server.lock:
            got = [b for b in server.beacons if b.get("page") == "scale"]
        if got and want(got[-1]):
            return got[-1]
        assert time.time() < end, f"the scale page did not report what was expected: {got[-3:]}"
        g.pump(None, 0.5)


def buffer(g, win, want, seconds=120):
    end = time.time() + seconds
    while True:
        rows = [[int(v) for v in m[1:5]] for m in re.findall(BUFFER, g.out) if int(m[0]) == win]
        if rows and want(*rows[-1]):
            return rows[-1]
        assert time.time() < end, f"the bridge did not log the buffer expected for window {win}: {rows[-3:]}"
        g.pump(None, 0.5)


def stripes(g, name, box):
    for _ in range(20):
        px = g.shot(name)
        hit = find(px, box, TEAL, 2)
        if hit:
            break
        g.pump(None, 2)
    assert hit, "the device-pixel stripes were not drawn"
    y = (hit[1] + hit[3]) // 2
    row = [x for x in range(max(hit[0] - 4, box[0]), min(hit[2] + 5, box[2])) if near(px(x, y), TEAL, 40)]
    gaps = [b - a for a, b in zip(row, row[1:])]
    return px, row[-1] - row[0] + 1, sorted(set(gaps))


def scale(g, server, url, public):
    start(g, url, public)
    took = pkg(g, "install browser")
    evidence(f"pkg install browser took {took:.0f} s on a {pkgapp.WIDTH}x{pkgapp.HEIGHT} screen")
    win, fx, fy, fw, fh = launch(g)
    g.pump(None, 20)
    g.click(fx + fw // 2, fy + fh // 2, 1.0)
    g.key("meta_l-l", 2.0)
    type_text(g, SCALED + "\n")
    v = reported(g, server, lambda b: True)
    dpr, inner = float(v["dpr"]), int(v["inner"])
    assert dpr == 1.25, f"the page has a device pixel ratio of {dpr}, not the desktop's 1.25"
    bw, bh, pw, ph = buffer(g, win, lambda bw, bh, pw, ph: (bw, bh) == (pw, ph))
    assert pw == fw and bw == round(inner * dpr), f"buffer {bw}x{bh} in a {pw}x{ph} window {fw} wide, page {inner} CSS px"
    top = fy + fh - ph
    px, width, gaps = stripes(g, "scale-page", (fx, top, fx + pw, top + ph))
    bar = find(px, (fx, top, fx + pw, top + ph), NAVY)
    evidence(f"scale page: devicePixelRatio {dpr}, innerWidth {inner}; bridge buffer {bw}x{bh} in a {pw}x{ph} window; stripes {width} px wide, teal every {gaps} px; bar {bar and bar[:4]}")
    assert gaps == [2] and abs(width - 250) <= 2, f"one-device-pixel stripes were drawn {width} px wide with teal every {gaps} px, so the page was scaled"
    assert bar and bar[0] <= fx + 4 and bar[2] >= fx + pw - 6, f"the page does not fill the window: bar {bar}"

    g.move(fx + fw - 2, fy + fh // 2)
    g.send("mouse_button 1", 0.3)
    for i in range(1, 5):
        g.move(fx + fw - 2 - 50 * i, fy + fh // 2)
    g.send("mouse_button 0", 0.8)
    nw = fw - 200
    bw, bh, pw, ph = buffer(g, win, lambda bw, bh, pw, ph: pw == nw and (bw, bh) == (pw, ph), 180)
    v = reported(g, server, lambda b: int(b["inner"]) == round(nw / dpr), 180)
    px, width, gaps = stripes(g, "scale-resized", (fx, top, fx + pw, top + ph))
    bar = find(px, (fx, top, fx + pw, top + ph), NAVY)
    evidence(f"dragged the right edge 200 px left: bridge buffer {bw}x{bh} in a {pw}x{ph} window; the page reported innerWidth {v['inner']} (report {v['n']}); stripes {width} px wide, teal every {gaps} px; bar {bar and bar[:4]}")
    assert gaps == [2] and abs(width - 250) <= 2, f"after the resize the stripes were {width} px wide with teal every {gaps} px"
    assert bar and bar[0] <= fx + 4 and fx + pw - 6 <= bar[2] < fx + pw, f"after the resize the page does not fill the window: bar {bar}"
    assert b"error on object" not in g.out, "the bridge reported a protocol error"
    close(g)
    quiet(g, 0, "Cog could not reach the Wayland bridge")


def start(g, url, public):
    g.expect("desktop: ", "the desktop did not start", 180)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "login failed")
    term = [int(v) for v in g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open")]
    end = time.time() + 120
    while b"dhcp: eth0 received an acknowledgement" not in g.out or b"wayland: listening on /run/user/0/wayland-0" not in g.out:
        if time.time() > end:
            raise AssertionError("no DHCP lease or no Wayland bridge")
        g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 1.0)
    g.shell(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not take the test repository")
    return term


def run(g, server, url, public, publish, new):
    start(g, url, public)
    before = answer(g, "df -h")
    took = pkg(g, "install browser")
    got = have(g)
    assert got.get("browser") == OLD and got.get("cog") == OLD and "cog-libs" not in got, f"pkg install browser from the {OLD} repository gave {got}"
    assert present(g, "/usr/lib/libcogcore.so.9")["/usr/lib/libcogcore.so.9"], f"browser {OLD} did not put libcogcore in /usr/lib"
    evidence(f"pkg install browser installed the {OLD} layout in {took:.0f} s: {got}")
    evidence("df -h before:\n" + "\n".join(before) + "\ndf -h after:\n" + "\n".join(answer(g, "df -h")))

    publish(101, "new")
    took = pkg(g, "upgrade")
    got = have(g)
    assert all(got.get(p) == new[p] for p in PACKAGES), f"pkg upgrade from {OLD} left {got}, expected {new}"
    where = present(g, "/usr/lib/libcogcore.so.9", "/usr/lib/cog/libcogcore.so.9", "/usr/share/licenses/cog-libs/cog/COPYING")
    assert where == {"/usr/lib/libcogcore.so.9": False, "/usr/lib/cog/libcogcore.so.9": True, "/usr/share/licenses/cog-libs/cog/COPYING": True}, f"after pkg upgrade: {where}"
    evidence(f"pkg upgrade from {OLD} took {took:.0f} s: libcogcore moved from browser to cog-libs (/usr/lib/cog), installed {got}")
    g.shell("ls -l /Packages/cog.app /usr/lib/libWPEWebKit-2.0.so.1 /usr/libexec/wpe-webkit-2.0", "WPEWebProcess", "the browser files are missing")
    browse(g, server, url, True)

    took = pkg(g, "remove browser cog cog-libs wpewebkit webkit-libs icu web-fonts", 300)
    got = have(g)
    gone = present(g, "/Packages/cog.app", "/usr/lib/libWPEWebKit-2.0.so.1", "/usr/lib/cog/libcogcore.so.9")
    assert not any(p in got for p in PACKAGES) and not any(gone.values()), f"pkg remove left {got} and {gone}"
    evidence(f"pkg remove took away every browser package in {took:.0f} s")
    took = pkg(g, "install cog")
    got = have(g)
    assert all(got.get(p) == new[p] for p in ["cog"] + NEEDS) and "browser" not in got, f"pkg install cog gave {got}"
    evidence(f"pkg install cog on its own installed {', '.join(NEEDS)} with it in {took:.0f} s")
    browse(g, server, url, False)

    pkg(g, "remove cog web-fonts", 300)
    publish(102, "plain")
    pkg(g, "update", 120)
    pkg(g, "install cog", 300)
    got = have(g)
    assert "cog" in got and "web-fonts" not in got, f"pkg install cog without listed needs gave {got}"
    publish(103, "new")
    pkg(g, "update", 120)
    g.serial("/Packages/cog.app; echo st=$?\n")
    st = g.expect_re(r"st=(\d+)", "running /Packages/cog.app did not finish", 120)[0]
    line = g.last(r"(cog\.app needs [^\r\n]*)")
    assert st != "0" and line == "cog.app needs web-fonts, which is not installed; run pkg install cog to add it", f"/Packages/cog.app without web-fonts said {line!r} (status {st})"
    assert b"Error loading shared library" not in g.out[-4096:], "the loader ran although a package was missing"
    evidence(f"/Packages/cog.app without web-fonts: {line}")
    took = pkg(g, "install cog")
    got = have(g)
    assert all(got.get(p) == new[p] for p in ["cog"] + NEEDS), f"pkg install cog did not add the missing web-fonts: {got}"
    evidence(f"pkg install cog added the missing web-fonts in {took:.0f} s")
    quiet(g, 0, "Cog could not reach the Wayland bridge")


def display(g, server, url, public):
    tx, ty, tw, th = start(g, url, public)
    assert named(processes(g), "zsh"), "the Terminal does not run zsh, so this test would not try the environment zsh gives programs"
    took = pkg(g, "install browser")
    evidence(f"pkg install browser took {took:.0f} s; the Terminal runs zsh")
    browse(g, server, url, False)

    g.mark = len(g.out)
    g.click(tx + tw // 2, ty + th // 2, 1.0)
    type_text(g, f"cog {LOCAL}\n")
    began = time.time()
    win, fx, fy, fw, fh = window(g, "cog typed in the Terminal did not open a window")
    check_page(g, "display-terminal", (max(fx, 0), max(fy, 0) + 30, min(fx + fw, pkgapp.WIDTH), min(fy + fh, pkgapp.HEIGHT)), RED, TEAL)
    evidence(f"cog typed in the Terminal (zsh) opened window {win} {fw}x{fh} and drew the file:// page after {time.time() - began:.0f} s")
    close(g)

    pid = named(processes(g), "wayland.app")[0].split()[1]
    g.mark = len(g.out)
    g.serial(f"/usr/bin/zsh -c 'kill -9 {pid}'\n")
    g.expect("desktop: the Wayland bridge ended with status 137; starting it again", "the desktop did not start the Wayland bridge again", 30)
    g.expect("wayland: listening on /run/user/0/wayland-0", "the new Wayland bridge is not listening", 60)
    evidence(f"kill -9 {pid} of the Wayland bridge: the desktop started it again")
    browse(g, server, url, False)

    for c in ("kioskctl app Browser", f"kioskctl args {LOCAL}", "kioskctl user root", "kioskctl on"):
        answer(g, c)
    mark = len(g.out)
    g.serial("reboot\n")
    g.expect("shutdown: restarting", "reboot did not start", 60)
    began = time.time()
    g.expect("kiosk: Browser is on the screen (1280x720", "the Browser did not come up in kiosk mode", 600)
    check_page(g, "display-kiosk", (0, 0, pkgapp.WIDTH, pkgapp.HEIGHT), RED, TEAL)
    crashes = re.findall(rb"kiosk: Browser ended[^\r\n]*|cog\.app crashed[^\r\n]*", g.out[mark:])
    assert not crashes, f"the Browser ended in kiosk mode: {[c.decode(errors='replace') for c in crashes]}"
    evidence(f"kiosk mode: the Browser filled the screen and drew the file:// page {time.time() - began:.0f} s after the restart")
    quiet(g, 0, "Cog could not reach the Wayland bridge")


def main():
    pkgs, cpio = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    rest = sys.argv[3:]
    if "--" not in rest:
        raise SystemExit("usage: browser-test.py PKGS OUT.cpio MKCPIO-ARGS... -- QEMU...")
    split = rest.index("--")
    parts, qemu = rest[:split], rest[split + 1:]
    missing = [p for p in PACKAGES if not os.path.isfile(os.path.join(pkgs, p + (".app" if p == "cog" else ".pkg")))]
    if missing:
        raise SystemExit(f"FAIL: not built: {', '.join(missing)} (make browserpkg)")
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "browser-shots")))
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-browser-")
    www, docs = os.path.join(tmp, "www"), os.path.join(tmp, "docs")
    os.makedirs(www)
    os.makedirs(docs)
    server = Server(www)
    url = f"http://10.0.2.2:{server.port}/"
    png(os.path.join(docs, "browser-pattern.png"), 128, 64, ORANGE, NAVY)
    shutil.copy(os.path.join(docs, "browser-pattern.png"), os.path.join(www, "pattern.png"))
    hexs = lambda c: "#%02x%02x%02x" % c
    with open(os.path.join(docs, "browser-test.html"), "w") as f:
        f.write(PAGE.format(title="Local page", left=hexs(RED), right=hexs(TEAL), image="browser-pattern.png", beacon=f"{url}beacon", page="file"))
    with open(os.path.join(docs, "browser-scale.html"), "w") as f:
        f.write(SCALE_PAGE.format(bar=hexs(NAVY), stripe=hexs(TEAL), beacon=f"{url}beacon"))
    with open(os.path.join(www, "web.html"), "w") as f:
        f.write(PAGE.format(title="Web page", left=hexs(PURPLE), right=hexs(TEAL), image="pattern.png", beacon="/beacon", page="http"))
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"docs={docs}"] + parts, check=True)
    key = os.path.join(tmp, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    pack = os.environ.get("BRAMBLE_PACK", "")
    if not os.path.isfile(pack):
        raise SystemExit("FAIL: BRAMBLE_PACK must name the pack tool (make test-browser sets it)")
    old, plain = old_packages(pkgs, tmp, pack)
    publish = publisher(pkgs, old, plain, www, key)
    mode = os.environ.get("BRAMBLE_BROWSER_TEST", "")
    shown = mode in ("display", "scale")
    publish(100, "new" if shown else "old")
    new = {p: open(os.path.join(pkgs, p + ".version")).read().strip() for p in PACKAGES}
    sd = os.path.join(tmp, "sd.img")
    card(sd)
    if mode == "scale":
        pkgapp.WIDTH, pkgapp.HEIGHT = 1920, 1080
    g = pkgapp.Guest(qemu + ["-drive", f"if=sd,format=raw,file={sd}"], tmp, shots)
    try:
        if mode == "scale":
            scale(g, server, url, public)
        elif shown:
            display(g, server, url, public)
        else:
            run(g, server, url, public, publish, new)
    finally:
        g.close()
        server.httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    if mode == "scale":
        print("\nPASS: browser scale: on a 1920x1080 desktop at scale 1.25 the page renders at a device pixel ratio of 1.25 into a buffer the size of the window, one-device-pixel stripes stay one pixel apart, and after dragging the window narrower the page lays out again to the new width and still fills the window")
        return
    if shown:
        print("\nPASS: browser display: with zsh in the Terminal, the Browser opened from the Launchpad and from cog in the Terminal, again from the Launchpad after the Wayland bridge was killed and restarted, and full screen in kiosk mode, each drawing the page, with no 'Failed to connect to display' on the serial line or the app output")
        return
    print(f"\nPASS: browser: upgraded from the {OLD} layout (libcogcore moved to cog-libs), opened from the Launchpad, a file:// page with CSS layout, an image and JavaScript, an http:// page from the host, and back; pkg install cog alone brings what it needs and the Browser opens; a missing dependency gives one line and pkg install cog adds it")


if __name__ == "__main__":
    main()
