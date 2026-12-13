#!/usr/bin/env python3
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
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pkgapp = load("pkgapp", "pkgapp-test.py")
pkgapp.TIMEOUT = 5400
START = 2048
CARD = 4 << 30
PACKS = "bramble-packages.cpio"
TEAL = (0x2A, 0x9D, 0x8F)
PAGE = b'<!doctype html><html><head><title>Bramble Firefox</title></head><body style="margin:0;background:#2a9d8f;color:#fff;font:40px sans-serif"><h1 id="h">Firefox on Bramble</h1><script>document.getElementById("h").textContent += " " + 6 * 7;</script></body></html>'
WINDOW = r"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)"
KERNEL = re.compile(rb"[^\r\n]*(?:unknown system call|crashed|seccomp kill|out of memory|killed by the memory)[^\r\n]*")
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", ":": "shift-semicolon", "=": "equal", "_": "shift-minus"}
DEBIAN = "/usr/compat/debian/usr/bin"


def card(path, packs):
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
        while chunk := p.read(1 << 24):
            if chunk.count(0) == len(chunk):
                f.seek(len(chunk), 1)
            else:
                f.write(chunk)
        f.truncate(CARD)
    os.remove(part)
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), path, str(START), packs, PACKS], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: {PACKS} could not go on the test card: {done.stdout.strip()}")


def save_png(px, w, h, path):
    raw = b"".join(b"\0" + b"".join(bytes(px(x, y)) for x in range(w)) for y in range(h))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))


def teal_in(px, box):
    x0, y0, x1, y1 = box
    teal = white = total = 0
    for y in range(y0, y1, 4):
        for x in range(x0, x1, 4):
            p = px(x, y)
            total += 1
            teal += all(abs(p[i] - TEAL[i]) <= 8 for i in range(3))
            white += min(p) >= 235
    return teal, white, total


def type_text(g, text):
    for c in text:
        g.send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.08)


def answer(g, command, seconds=120):
    start = len(g.out)
    g.serial(f"{command}; echo out$?end\n")
    g.expect_re(r"out\d+end", f"{command} did not answer", seconds)
    rows = g.out[start:g.mark].decode(errors="replace").splitlines()
    return [r for r in rows if command not in r and not re.search(r"out(\d+|\$\?)end", r)]


def main():
    packs, cpio = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    rest = sys.argv[3:]
    if "--" not in rest or not os.path.isfile(packs):
        raise SystemExit("usage: firefox-desktop-test.py PACKAGES.cpio OUT.cpio MKCPIO-ARGS... -- QEMU...")
    split = rest.index("--")
    parts, qemu = rest[:split], rest[split + 1:]
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "firefox-desktop-shots")))
    os.makedirs(shots, exist_ok=True)
    scratch = os.environ.get("BRAMBLE_SCRATCH") or None
    tmp = tempfile.mkdtemp(prefix="bramble-firefox-", dir=scratch)
    from_serial = os.environ.get("BRAMBLE_FIREFOX_FROM") == "serial"
    seen = []

    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append(self.path)
            self.send_response(200 if self.path == "/page.html" else 404)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(PAGE)))
            self.end_headers()
            self.wfile.write(PAGE)

        def log_message(self, *a):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://10.0.2.2:{server.server_address[1]}/page.html"
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio] + parts, check=True)
    sd = os.path.join(tmp, "sd.img")
    card(sd, packs)
    print(f"firefox-desktop: test card {sd} with {PACKS} ({os.path.getsize(packs) >> 20} MiB)", flush=True)
    g = pkgapp.Guest(qemu + ["-drive", f"if=sd,format=raw,file={sd}"], tmp, shots)
    notes, failed, began = [], None, time.time()
    try:
        g.expect_re(r"pkg: installed (\d+) of (\d+) packages from the card image", "the packages on the card were not installed", 2400)
        installed = g.last(r"pkg: installed (\d+) of (\d+) packages from the card image")
        notes.append(f"installed {installed[0]} of {installed[1]} packages from {PACKS} in {time.time() - began:.0f} s after power on")
        g.expect("desktop: ", "the desktop did not start", 600)
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "login failed")
        g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal did not open")
        end = time.time() + 180
        while b"dhcp: eth0 received an acknowledgement" not in g.out or b"wayland: listening on /run/user/0/wayland-0" not in g.out:
            assert time.time() < end, "no DHCP lease or no Wayland bridge"
            g.pump(None, 0.5)
        g.serial("root\n")
        g.pump(None, 0.5)
        g.serial("root\n")
        g.pump(None, 1.0)
        swap = answer(g, "swapctl default 1G; swapon -a; free -m", 600)
        notes.append("memory before Firefox:\n    " + "\n    ".join(r for r in swap if r.strip()))
        launched = time.time()
        if from_serial:
            g.serial(f"{DEBIAN}/env HOME=/tmp XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=wayland-0 MOZ_LOG=Widget:3 /Packages/firefox.app {url}\n")
        else:
            dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", g.out)[-1].split()]
            g.mark = len(g.out)
            g.click(dock[1], dock[-1], 1.0)
            g.expect_re(r"launchpad: (\d+) apps, (\d+) installed", "the Launchpad did not open from the dock")
            tiles = {}
            for part in g.last(r"launchpad: tiles ([^\r\n]*)").split("; "):
                n, at = part.rsplit("@", 1)
                tiles[n] = tuple(int(v) for v in at.split(","))
            assert "Firefox" in tiles, f"the Launchpad has no Firefox tile: {sorted(tiles)}"
            save_png(g.shot("launchpad"), pkgapp.WIDTH, pkgapp.HEIGHT, os.path.join(shots, "launchpad.png"))
            g.click(*tiles["Firefox"], 1.0)
            g.expect("desktop: opening /Packages/firefox.app in a terminal", "the Firefox tile did not start the launcher")
            launched = time.time()
        win, fx, fy, fw, fh = (int(v) for v in g.expect_re(WINDOW, "Firefox did not open a window through the Wayland bridge", 1200))
        notes.append(f"Firefox opened Wayland window {win}, {fw}x{fh} at {fx},{fy}, {time.time() - launched:.0f} s after it was started")
        g.pump(None, 30)
        save_png(g.shot("firefox-window"), pkgapp.WIDTH, pkgapp.HEIGHT, os.path.join(shots, "firefox-window.png"))
        box = (max(fx, 0) + 4, max(fy, 0) + 30, min(fx + fw, pkgapp.WIDTH) - 4, min(fy + fh, pkgapp.HEIGHT) - 4)
        if not from_serial:
            g.click(fx + fw // 2, fy + fh // 2, 1.0)
            g.key("ctrl-l", 2.0)
            type_text(g, url + "\n")
        typed = time.time()
        ok = None
        while time.time() < typed + 900:
            g.pump(None, 10)
            px = g.shot("firefox-page")
            teal, white, total = teal_in(px, box)
            if teal > total // 3 and white > 20:
                ok = (teal, white, total)
                save_png(px, pkgapp.WIDTH, pkgapp.HEIGHT, os.path.join(shots, "firefox-page.png"))
                break
        notes.append(f"the host served {seen}")
        assert "/page.html" in seen, "Firefox never asked the host for the page"
        assert ok, "the page's teal and white heading never showed in the window"
        notes.append(f"the page was drawn {time.time() - typed:.0f} s after the address was typed: {ok[0]} of {ok[2]} samples teal, {ok[1]} white")
        if not from_serial:
            rows = answer(g, f"{DEBIAN}/bash -c 'for f in /proc/[0-9]*/status; do n=$({DEBIAN}/head -1 $f); s=$({DEBIAN}/grep ^Seccomp: $f); echo \"$n $s\"; done' | {DEBIAN}/grep -i -e firefox -e web -e socket -e rdd; free -m")
            notes.append("processes and memory with the page open:\n    " + "\n    ".join(r for r in rows if r.strip()))
    except AssertionError as e:
        failed = str(e)
        try:
            save_png(g.shot("firefox-failed"), pkgapp.WIDTH, pkgapp.HEIGHT, os.path.join(shots, "firefox-failed.png"))
            rows = answer(g, "ps aux | grep -v kernel; free -m", 60)
            notes.append("processes and memory when it stopped:\n    " + "\n    ".join(r for r in rows if r.strip()))
        except Exception:
            pass
    finally:
        g.close()
        server.shutdown()
        if os.environ.get("BRAMBLE_KEEP_CARD") != "1":
            shutil.rmtree(tmp, ignore_errors=True)
    print("\n==== Firefox on the Pi 3 desktop ====")
    for n in notes:
        print("    " + n)
    for line in sorted(set(KERNEL.findall(g.out))):
        print("    kernel said: " + line.decode(errors="replace").strip())
    print(f"    screenshots in {shots}")
    if failed:
        print(f"\nFAIL: {failed}")
        return 1
    print("\nPASS: Firefox opened from the Launchpad as a Wayland window on the Pi 3 desktop and drew a page from the host" if not from_serial else "\nPASS: Firefox started from the serial console opened a window and drew the page")
    return 0


if __name__ == "__main__":
    sys.exit(main())
