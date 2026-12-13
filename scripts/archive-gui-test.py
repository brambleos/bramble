#!/usr/bin/env python3
# The Archive Utility on the desktop: boot the Pi 3 GUI image with the app, the published
# tar tools, a ZIP and a tar.gz in /Applications, then drive the real thing — open the tar.gz
# from the Terminal the way a double-click in Files does, watch the window extract it, close
# it, and check the files landed beside the archive. The ZIP extractors are left out, so
# opening the ZIP offers Open Packages; Packages opens with bsdunzip selected, installs it
# from a local signed repository, and the waiting window then extracts the ZIP by itself.
# Then launch it with nothing and pick an archive from the list it shows, which is what the
# Launchpad click does, and double-click a ZIP and a tar.gz on the desktop.
#
#   python3 -I scripts/archive-gui-test.py ARCHIVE.app APPS_DIR OUT.cpio SYSAPPS_DIR <qemu and its arguments, as the Makefile passes them>
import importlib.util
import io
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

TIMEOUT = 600
WIDTH, HEIGHT = 1280, 720
NAMES = {"!": "shift-1", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "*": "shift-8", "=": "equal", "+": "shift-equal", ";": "semicolon", "\\": "backslash", "|": "backslash", ">": "shift-dot", "_": "shift-minus", ":": "shift-semicolon"}
# The window the app asks for, in points; the frame adds the title bar on top.
WIN_W, WIN_H = 470, 352
BACKENDS = ["bsdunzip.app", "unzip.app", "bsdtar.app", "tar.app", "gzip.app"]
STAGED = ["bsdtar.app", "tar.app", "gzip.app"]


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def make_stage(archive_app, apps_dir, stage):
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    shutil.copy(archive_app, stage)
    missing = [b for b in BACKENDS if not os.path.isfile(os.path.join(apps_dir, b))]
    if missing:
        sys.exit(f"FAIL: the archive tools are missing from {apps_dir}: {', '.join(missing)}; run make archivers")
    for backend in STAGED:
        shutil.copy(os.path.join(apps_dir, backend), stage)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("root.txt", b"gui archive test\n")
        z.writestr(zipfile.ZipInfo("a/inner.txt"), b"inner\n")
    with open(os.path.join(stage, "testgui.zip"), "wb") as f:
        f.write(buf.getvalue())
    with tarfile.open(os.path.join(stage, "testtar.tar.gz"), "w:gz") as t:
        for name, data in (("top.txt", b"gui tar test\n"), ("b/deep.txt", b"deep\n")):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))


def make_repo(apps_dir, work):
    www = os.path.join(work, "www")
    os.makedirs(www)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    version_file = os.path.join(apps_dir, "bsdunzip.version")
    version = open(version_file).read().strip() if os.path.isfile(version_file) else "1.0"
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        f.write(f"bsdunzip {version} {os.path.join(apps_dir, 'bsdunzip.app')} ZIP extractor from libarchive\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, www, key, "100"], check=True, capture_output=True)
    repo = load("pkgrepo", "pkgrepo.py")
    return www, repo.public_key(repo.read_key(key)).hex(), version


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    archive_app = os.path.abspath(sys.argv[1])
    apps_dir = os.path.abspath(sys.argv[2])
    cpio = os.path.abspath(sys.argv[3])
    sysapps_dir = os.path.abspath(sys.argv[4])
    system_dir = os.path.abspath(sys.argv[5])
    daemons_dir = os.path.abspath(sys.argv[6])
    qemu = sys.argv[7:]
    if not os.path.isfile(archive_app):
        sys.exit(f"FAIL: {archive_app} is missing; build it with bramble-app first")
    stage = cpio + ".d"
    make_stage(archive_app, apps_dir, stage)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps={stage}", f"system={system_dir}", f"sysapps={sysapps_dir}", f"daemons={daemons_dir}"], check=True)

    tmp = tempfile.mkdtemp(prefix="bramble-archive-gui-")
    www, public, version = make_repo(apps_dir, tmp)
    httpd = load("nettest", "net-test.py").serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-device", "usb-net,netdev=n0", "-netdev", "user,id=n0", "-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    pos = [WIDTH // 2, HEIGHT // 2]

    def pump(until, seconds):
        nonlocal out
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and re.search(until.encode(), out[mark:]):
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(proc.stdout.fileno(), 65536)
                if not chunk:
                    return False
                out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or re.search(until.encode(), out[mark:]) is not None

    def fail(why):
        print(f"\nFAIL: {why}")
        sys.exit(1)

    def send(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        pump(None, wait)

    def expect(pattern, why, seconds=40):
        nonlocal mark
        if not pump(pattern, seconds):
            fail(f"{why}: did not see {pattern!r}")
        m = re.search(pattern.encode(), out[mark:])
        mark += m.end()
        return m

    def type_text(text):
        for c in text:
            send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.06)

    def go(x, y):
        send(f"mouse_move {x - pos[0]} {y - pos[1]}", 0.3)
        pos[0], pos[1] = x, y

    def click():
        send("mouse_button 1", 0.15)
        send("mouse_button 0", 0.5)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        send(f"screendump {path}", 0.5)
        for _ in range(40):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            pump(None, 0.1)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.path.join(os.environ["BRAMBLE_SHOTS"], name + ".ppm"))
        return pixels(path)

    try:
        expect("desktop: ", "the desktop did not start", 120)
        for _ in range(50):
            try:
                mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                mon.connect(sock_path)
                break
            except OSError:
                time.sleep(0.1)
        pump(None, 1.5)
        type_text("root\n")
        expect("desktop: root logged in", "login failed")
        expect("Type help to see the commands", "no terminal after login")
        pump(None, 1)

        titles = []

        def window(why):
            m = expect(r"desktop: Archive Utility opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", why)
            fx, fy, fw, fh = (int(v) for v in m.groups()[1:])
            scale = fw / WIN_W
            titles.append(fh - round(WIN_H * scale))
            return fx, fy + fh - round(WIN_H * scale), scale

        def button(at, scale, right):
            fx, fy = at
            return fx + round((WIN_W - 16 - 42 - right) * scale), fy + round((WIN_H - 14 - 14) * scale)

        # The archives in /Applications are read-only there, so bring copies home first —
        # that is where a downloaded archive would be anyway.
        type_text("cp /Applications/testgui.zip /Applications/testtar.tar.gz /root/\n")
        pump(None, 1.5)

        # Open the tar.gz the way Files does: the app, with the archive as its argument.
        type_text("/Applications/archive.app /root/testtar.tar.gz\n")
        fx, fy, scale = window("the Archive Utility window did not open")
        pump(None, 4)
        _, _, px = shot("archive-extracting")
        # The log panel is dark and sits two thirds down the window; its right edge stays
        # empty however long the tool's output is.
        panel = px(fx + round((WIN_W - 24) * scale), fy + round(150 * scale))
        assert sum(panel) < 240, f"the Archive Utility window was not drawn (panel sample {panel})"

        # Close it; the desktop reports the exit status, and 0 means the extraction said done.
        go(*button((fx, fy), scale, 0))
        click()
        expect(r"desktop: archive\.app \(process \d+\) ended with status 0", "closing the window did not end the Archive Utility, or the extraction failed")
        pump(None, 1)
        type_text("cat /root/testtar/top.txt\n")
        expect("gui tar test", "the tar.gz did not extract the original text")
        type_text("cat /root/testtar/b/deep.txt\n")
        expect(r"\ndeep\s", "the nested file did not come out of the tar.gz")

        # No ZIP extractor is installed: the window says which package it needs and offers to
        # open Packages with it selected. Packages installs it from a local signed repository,
        # and the waiting window notices and extracts the archive by itself.
        end = time.time() + 90
        while b"dhcp: eth0 received an acknowledgement" not in out:
            if time.time() > end:
                fail("no DHCP lease on the simulated USB network")
            pump(None, 0.5)
        type_text(f"pkg repo {url} {public}\n")
        expect("Repository set", "pkg repo did not take the test repository")
        type_text("/Applications/archive.app /root/testgui.zip\n")
        since = mark
        expect(r"archive: /root/testgui\.zip needs bsdunzip", "the Archive Utility did not notice the ZIP needs bsdunzip")
        mark = since
        fx, fy, scale = window("the Archive Utility window did not open for the ZIP")
        pump(None, 2)
        _, _, px = shot("archive-needs-packages")
        ox, oy = button((fx, fy), scale, 110)
        blue = px(ox - round(50 * scale), oy)
        assert blue[2] > 200 and blue[0] < 80, f"no Open Packages button beside Close (sample {blue})"
        go(ox, oy)
        click()
        since = mark
        expect("archive: asked Packages to show bsdunzip", "clicking Open Packages did nothing")
        mark = since
        expect(r"desktop: opening --show=bsdunzip with /System/Applications/packages\.app", "the desktop did not open Packages for bsdunzip")
        m = expect(r"desktop: Packages opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Packages did not open a window")
        wx, wy = int(m[1]), int(m[2]) + titles[-1]
        expect("packages: showing bsdunzip", "Packages did not select bsdunzip once its list was fresh", 90)
        m = expect(r"packages: button Install at (\d+) (\d+)", "Packages did not offer Install for bsdunzip")
        pump(None, 1)
        shot("packages-shows-bsdunzip")
        go(wx + int(m[1]), wy + int(m[2]))
        click()
        expect("packages: running pkg install bsdunzip", "clicking Install in Packages did not start pkg install")
        since = mark
        expect("packages: finished Install bsdunzip with status 0", "Packages did not install bsdunzip", 120)
        mark = since
        expect("archive: bsdunzip is installed now; opening /root/testgui.zip", "the waiting Archive Utility did not notice bsdunzip", 15)
        pump(None, 1)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: packages\.app \(process \d+\) ended with status 0", "Packages did not quit")
        pump(None, 3)
        shot("archive-installed-extracted")
        go(*button((fx, fy), scale, 0))
        click()
        if not pump(r"desktop: archive\.app \(process \d+\) ended with status 0", 6):
            click()
        expect(r"desktop: archive\.app \(process \d+\) ended with status 0", "the ZIP did not extract after bsdunzip was installed")
        pump(None, 1)
        type_text("cat /root/testgui/root.txt\n")
        expect("gui archive test", "the extracted file does not hold the original text")
        type_text("cat /root/testgui/a/inner.txt\n")
        expect(r"\ninner\s", "the nested file did not come out")
        type_text("pkg installed\n")
        expect(f"bsdunzip {version}", "pkg does not list bsdunzip as installed")

        # Now with nothing to open: the window lists the archives in the home folders and a
        # click on one extracts it, which is what the Launchpad and Files lead into.
        type_text("rm -rf /root/testgui\n")
        pump(None, 1)
        type_text("/Applications/archive.app\n")
        fx, fy, scale = window("the listing window did not open")
        pump(None, 2)
        _, _, px = shot("archive-listing")
        go(fx + round(WIN_W / 2 * scale), fy + round((76 + 23) * scale))
        click()
        pump(None, 4)
        shot("archive-listed-done")
        go(*button((fx, fy), scale, 0))
        click()
        expect(r"desktop: archive\.app \(process \d+\) ended with status 0", "the listing did not end cleanly after extracting")
        pump(None, 1)
        type_text("cat /root/testgui/root.txt\n")
        expect("gui archive test", "the archive picked from the list did not extract")

        # The chain a double-click runs: the desktop shows the archive as an icon, the desktop
        # logs where, and a double click there resolves the extension to the windowed app.
        for name, check, text in (("testgui.zip", "testgui/a/inner.txt", r"\ninner\s"), ("testtar.tar.gz", "testtar/b/deep.txt", r"\ndeep\s")):
            type_text(f"cp /Applications/{name} /root/Desktop/\n")
            m = expect(rf"desktop: icons [^\r\n]*{re.escape(name)}@(\d+),(\d+),(\d+),(\d+)", f"the desktop did not show {name}")
            ix, iy, iw, ih = (int(v) for v in m.groups())
            pump(None, 1)
            go(ix + iw // 2, iy + ih // 2)
            send("mouse_button 1", 0.08)
            send("mouse_button 0", 0.1)
            pump(None, 0.15)
            send("mouse_button 1", 0.08)
            send("mouse_button 0", 0.6)
            expect(rf"desktop: opening /root/Desktop/{re.escape(name)} with /Applications/archive\.app", f"double-clicking {name} did not open the Archive Utility")
            fx, fy, scale = window(f"the window did not open for {name} from the desktop")
            pump(None, 4)
            go(*button((fx, fy), scale, 0))
            click()
            expect(r"desktop: archive\.app \(process \d+\) ended with status 0", f"the window for {name} did not finish cleanly")
            pump(None, 1)
            type_text(f"cat /root/Desktop/{check}\n")
            expect(text, f"the double-clicked {name} did not extract beside itself")

        print("\nPASS: the Archive Utility opens a tar.gz in a window and extracts it beside the original, offers Open Packages when no ZIP extractor is there, Packages opens with bsdunzip selected and installs it from a signed repository, the waiting window then extracts the ZIP, closes cleanly, lists and extracts from the home folders when opened with nothing, and a double-click on a ZIP or a tar.gz on the desktop extracts it")
        # Focus now belongs to whatever window was beneath the ones this test opened, and only
        # the login terminal mirrors to serial, so shut the machine down from the monitor.
        send("quit", 1.0)
        pump(None, 1.0)
        return
    finally:
        if mon:
            mon.close()
        if proc.poll() is None:
            proc.kill()
        httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()