#!/usr/bin/env python3
import importlib.util
import http.server
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pkgapp = load("pkgapp", "pkgapp-test.py")
pkgapp.TIMEOUT = 2400
browser = load("browser_test", "browser-test.py")

WINDOW = rb"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)"
CLIP = "vlc-test.mkv"
WHITE = (255, 255, 255)
SEGMENTS = [(220, 30, 30), (30, 200, 30), (30, 30, 220), (220, 220, 30), (220, 30, 220), (30, 220, 220), (230, 130, 30), (128, 128, 128)]
RED = SEGMENTS[0]
SECONDS = 5


def evidence(line):
    print(f"\n== {line}")


def near(a, b, slack=40):
    return all(abs(x - y) <= slack for x, y in zip(a, b))


def count(px, box, color, step=6):
    x0, y0, x1, y1 = box
    return sum(near(px(x, y), color) for y in range(y0, y1, step) for x in range(x0, x1, step))


def box_of(px, box, color, step=2):
    x0, y0, x1, y1 = box
    hits = [(x, y) for y in range(y0, y1, step) for x in range(x0, x1, step) if near(px(x, y), color, 30)]
    if not hits:
        return None
    return min(h[0] for h in hits), min(h[1] for h in hits)


def segment(px, box):
    counts = [count(px, box, c) for c in SEGMENTS]
    best = max(range(len(SEGMENTS)), key=lambda k: counts[k])
    return best if counts[best] > 50 else None


def make_clip(path):
    parts = "".join(f"color=c=0x{r:02X}{g:02X}{b:02X}:s=320x240:r=25:d={SECONDS}[c{k}];" for k, (r, g, b) in enumerate(SEGMENTS))
    total = SECONDS * len(SEGMENTS)
    graph = (parts + "".join(f"[c{k}]" for k in range(len(SEGMENTS))) + f"concat=n={len(SEGMENTS)}:v=1[bg];"
             f"color=c=white:s=40x40:r=25:d={total}[sq];[bg][sq]overlay=x='mod(t*60,280)':y=100,format=yuv420p")
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", graph, "-c:v", "libx264", "-preset", "veryfast",
                    "-qp", "12", "-g", "25", "-pix_fmt", "yuv420p", path], check=True)


def serve(root):
    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=root, **kwargs)

        def log_message(self, *args):
            pass

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd


def publish(work, root, key, vlc_dir, version):
    sdk = os.path.join(HERE, "..", "sdk")
    summary = dict(l.rstrip("\n").split(" ", 1) for l in open(os.path.join(sdk, "packages.txt")) if " " in l)
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        f.write(f"vlc-bin {version} {os.path.join(vlc_dir, 'vlc-bin.pkg')} {summary['vlc-bin']}\n")
        f.write(f"vlc {version} {os.path.join(vlc_dir, 'vlc.app')} {summary['vlc']}\n")
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, root, key, "100", "--info", os.path.join(sdk, "package-info.txt")], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: pkgrepo build: {done.stdout}{done.stderr}")


def answer(g, command):
    start = len(g.out)
    g.serial(f"{command}; echo out$?end\n")
    g.expect_re(r"out\d+end", f"{command} did not answer")
    return g.out[start:g.mark].decode(errors="replace")


def video(g, why, seconds=300):
    end = time.time() + seconds
    while True:
        m = re.search(WINDOW, g.out[g.mark:])
        if m:
            g.mark += m.end()
            return [int(v) for v in m.groups()]
        assert time.time() < end, f"{why}: no window after {seconds} s"
        g.pump(None, 0.5)


def square(g, name, inside):
    px = g.shot(name)
    return box_of(px, inside, WHITE)


def run(g, url, public):
    g.expect("desktop: ", "the desktop did not start", 180)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "login failed")
    end = time.time() + 120
    while b"dhcp: eth0 received an acknowledgement" not in g.out or b"wayland: listening on /run/user/0/wayland-0" not in g.out:
        assert time.time() < end, "no DHCP lease or no Wayland bridge"
        g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 1.0)
    g.shell(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not take the test repository")
    g.shell("pkg update", "2 packages (serial 100)", "pkg update did not see vlc and vlc-bin", 300)
    began = time.time()
    text = answer(g, "pkg install vlc")
    assert "Installed vlc-bin" in text and "Installed vlc " in text, f"pkg install vlc did not install vlc and vlc-bin: {text[-300:]}"
    evidence(f"pkg install vlc brought vlc-bin with it in {time.time() - began:.0f} s")
    g.expect_re(r"launchpad: prepared \d+ apps", "the Launchpad did not notice the new app in /Packages", 60)

    dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", g.out)[-1].split()]
    g.click(dock[1], dock[-1], 1.0)
    g.expect_re(r"launchpad: (\d+) apps, (\d+) installed", "the Launchpad did not open from the dock")
    tiles = {}
    for part in g.last(r"launchpad: tiles ([^\r\n]*)").split("; "):
        n, at = part.rsplit("@", 1)
        tiles[n] = tuple(int(v) for v in at.split(","))
    assert "VLC" in tiles, f"the Launchpad has no VLC tile: {sorted(tiles)}"
    g.shot("vlc-launchpad")
    g.click(*tiles["VLC"], 1.0)
    g.expect("desktop: opening /Packages/vlc.app", "the VLC tile did not start vlc.app")
    g.expect("vlc: showing the open panel", "vlc.app started with no file did not show its open panel", 120)
    g.pump(None, 3)
    g.shot("vlc-open-panel")
    evidence("the VLC tile opened the Open a file with VLC panel")

    g.key("ret", 1.0)
    g.expect(f"vlc: playing /System/Library/Documents/{CLIP}", "Return in the open panel did not start VLC on the clip", 60)
    win, fx, fy, fw, fh = video(g, "VLC did not open a window through the Wayland bridge")
    title_h = fh - round(fw * 240 / 320)
    if not 16 <= title_h <= 80:
        title_h = 40
    inside = (max(fx, 0) + 4, max(fy, 0) + title_h + 4, min(fx + fw, pkgapp.WIDTH) - 4, min(fy + fh, pkgapp.HEIGHT) - 4)
    red = 0
    for _ in range(20):
        g.pump(None, 1)
        px = g.shot("vlc-video")
        red = count(px, inside, RED)
        if red > 50:
            break
    assert red > 50, f"the VLC window does not show the red clip ({red} red samples in {inside})"
    evidence(f"VLC opened window {win} {fw}x{fh} at {fx},{fy} through the Wayland bridge and shows the clip ({red} red samples)")

    s1 = square(g, "vlc-moving-1", inside)
    g.pump(None, 1.0)
    s2 = square(g, "vlc-moving-2", inside)
    assert s1 is not None and s2 is not None and s1 != s2, f"the video does not play on: the square stayed at {s1}"
    evidence(f"the video plays on in the window: the square moved from {s1} to {s2}")

    g.click(fx + fw // 2, fy + fh // 2, 1.0)
    g.key("spc", 2.0)
    a = square(g, "vlc-paused-1", inside)
    g.pump(None, 2.5)
    b = square(g, "vlc-paused-2", inside)
    assert a is not None and a == b, f"space did not pause: the square moved from {a} to {b}"
    g.key("spc", 2.5)
    c = square(g, "vlc-playing", inside)
    assert c is not None and c != b, f"space did not resume: the square stayed at {c}"
    evidence(f"space paused (square stayed at {a}) and resumed (square moved to {c})")

    before = segment(g.shot("vlc-before-seek"), inside)
    assert before is not None and before + 2 < len(SEGMENTS), f"the clip is in part {before} of {len(SEGMENTS)} before Right, too late to check a 10 s jump"
    g.key("right", 1.0)
    pressed = time.time()
    after = before
    for _ in range(4):
        g.pump(None, 0.5)
        after = segment(g.shot("vlc-seek"), inside)
        if after is not None and after >= before + 2:
            break
    assert after is not None and after >= before + 2, f"Right did not jump 10 s: the clip went from part {before} to part {after} ({SECONDS} s each)"
    evidence(f"Right jumped forward from part {before} to part {after} of the clip ({SECONDS} s each) {time.time() - pressed:.1f} s after the key")

    g.key("f", 1.0)
    full = 0
    for _ in range(15):
        g.pump(None, 1)
        px = g.shot("vlc-fullscreen")
        full = max(count(px, (40, 60, pkgapp.WIDTH - 40, pkgapp.HEIGHT - 40), c, 16) for c in SEGMENTS)
        total = ((pkgapp.WIDTH - 80) // 16 + 1) * ((pkgapp.HEIGHT - 100) // 16 + 1)
        if full > total * 4 // 10:
            break
    assert full > total * 4 // 10, f"f did not make the video fill the screen ({full} of {total} samples show the clip)"
    evidence(f"f made the video window full screen and the picture grew to {full} of {total} screen samples")

    g.key("q", 1.0)
    g.expect_re(r"wayland: client \d+ disconnected", "q did not quit VLC", 60)
    rows = answer(g, "ps aux")
    assert not re.search(r"/usr/bin/vlc|vlc\.app", rows), f"VLC is still running after q: {rows}"
    assert not re.search(rb"wayland\.app \(process \d+\) ended", g.out), "the Wayland bridge stopped"
    evidence("q quit VLC and the Wayland bridge kept running")


def main():
    vlc_dir, cpio = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    rest = sys.argv[3:]
    split = rest.index("--")
    parts, qemu = rest[:split], rest[split + 1:]
    if not shutil.which("ffmpeg"):
        raise SystemExit("the VLC desktop test makes its clip with ffmpeg on the host; install it first")
    version = open(os.path.join(vlc_dir, "vlc.version")).read().strip()
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "vlc-shots")))
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-vlc-desktop-")
    www, docs = os.path.join(tmp, "www"), os.path.join(tmp, "docs")
    os.makedirs(www)
    os.makedirs(docs)
    make_clip(os.path.join(docs, CLIP))
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"docs={docs}"] + parts, check=True)
    key = os.path.join(tmp, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = pkgapp.repo.public_key(pkgapp.repo.read_key(key)).hex()
    publish(tmp, www, key, vlc_dir, version)
    httpd = serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    sd = os.path.join(tmp, "sd.img")
    browser.card(sd)
    g = pkgapp.Guest(qemu + ["-drive", f"if=sd,format=raw,file={sd}"], tmp, shots)
    try:
        run(g, url, public)
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        try:
            g.shot("vlc-failure")
        except Exception:
            pass
        sys.exit(1)
    finally:
        g.close()
        httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\nPASS: vlc desktop: pkg install vlc brought vlc-bin, the Launchpad's VLC tile showed the open panel, Return played the clip in a Wayland window, and space, Right, f and q worked in it; screenshots in {shots}")


if __name__ == "__main__":
    main()
