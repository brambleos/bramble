#!/usr/bin/env python3
import os
import random
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import zlib

TIMEOUT = 600
WIDTH, HEIGHT = 1280, 720
PAGES = 6
HEAVY = 6
BROKEN = 4
HUGE = "1" + "0" * 40 + ".0"
CURVES = 50000
COLOURS = {1: (220, 60, 50), 2: (40, 170, 90), 3: (50, 90, 210), 4: (230, 190, 40), 5: (150, 70, 200), 6: (40, 190, 200)}
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "=": "equal", "_": "shift-minus"}
DOC = "/System/Library/Documents/pages.pdf"


def page_content(k):
    r, g, b = (c / 255 for c in COLOURS[k])
    ops = ["%.3f %.3f %.3f rg" % (r, g, b), "60 220 492 420 re f"]
    if k == HEAVY:
        rng = random.Random(k)
        for _ in range(CURVES):
            x, y = rng.uniform(40, 572), rng.uniform(40, 752)
            pts = " ".join("%.1f %.1f" % (x + rng.uniform(-40, 40), y + rng.uniform(-40, 40)) for _ in range(3))
            ops.append("%.2f %.2f %.2f RG %.2f w %.1f %.1f m %s c S" % (rng.random(), rng.random(), rng.random(), rng.uniform(0.3, 1.5), x, y, pts))
        ops.append("%.3f %.3f %.3f rg 60 220 492 420 re f" % (r, g, b))
        ops.append("0 0 0 rg BT /F1 40 Tf 250 400 Td (Zoom) Tj ET")
    ops.append("0 0 0 rg BT /F1 40 Tf 60 720 Td (Page %d of %d) Tj ET" % (k, PAGES))
    return ("\n".join(ops) + "\n").encode("ascii")


def make_pdf(path):
    out = bytearray(b"%PDF-1.4\n")
    offsets = []

    def emit(body):
        offsets.append(len(out))
        out.extend(b"%d 0 obj\n" % len(offsets) + body + b"\nendobj\n")

    kids = " ".join("%d 0 R" % (4 + 2 * i) for i in range(PAGES))
    emit(b"<< /Type /Catalog /Pages 2 0 R >>")
    emit(("<< /Type /Pages /Kids [%s] /Count %d >>" % (kids, PAGES)).encode("ascii"))
    emit(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    for k in range(1, PAGES + 1):
        size = f"{HUGE} {HUGE}" if k == BROKEN else "612 792"
        emit(("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 %s] /Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R >>" % (size, len(offsets) + 2)).encode("ascii"))
        data = zlib.compress(page_content(k), 9)
        emit(b"<< /Length %d /Filter /FlateDecode >>\nstream\n" % len(data) + data + b"\nendstream")
    xref = len(out)
    out.extend(b"xref\n0 %d\n0000000000 65535 f \n" % (len(offsets) + 1))
    for o in offsets:
        out.extend(b"%010d 00000 n \n" % o)
    out.extend(b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(offsets) + 1, xref))
    with open(path, "wb") as f:
        f.write(out)


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    if sys.argv[1] == "--make":
        make_pdf(sys.argv[2])
        return
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-preview-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None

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

    def send(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        pump(None, wait)

    def expect(pattern, why, seconds=30):
        nonlocal mark
        if not pump(pattern, seconds):
            raise AssertionError(f"{why}: did not see {pattern!r}")
        m = re.search(pattern.encode(), out[mark:])
        mark += m.end()
        return m

    def seen(pattern):
        return re.search(pattern.encode(), out) is not None

    def type_text(text):
        for c in text:
            send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.06)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        for _ in range(3):
            send(f"screendump {path}", 0.5)
            for _ in range(150):
                if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                    break
                pump(None, 0.1)
            if os.path.exists(path):
                break
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}")
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        return pixels(path)

    def colour(px, k, box):
        x0, y0, x1, y1 = box
        want = COLOURS[k]
        return sum(1 for y in range(y0, y1, 4) for x in range(x0, x1, 4) if all(abs(a - b) < 40 for a, b in zip(px(x, y), want)))

    def drawn(k):
        m = re.findall(rb"preview: page %d drawn in (\d+) ms at (\d+)x(\d+)" % k, out)
        return [int(v[0]) for v in m]

    try:
        expect("desktop: ", "the desktop did not start", 90)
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
        expect("terminal: tab 1 opened", "no Terminal window after login")
        pump(None, 1)
        type_text(f"/Applications/preview.app {DOC}\n")
        m = expect(r"Preview opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Preview did not open the PDF")
        fx, fy, fw, fh = (int(v) for v in m.groups())
        send("mouse_move -2000 2000", 0.3)
        box = (max(fx + 160, 0), max(fy, 0), min(fx + fw, WIDTH), min(fy + fh, HEIGHT))
        m = expect(r"preview: opened pages\.pdf \(6 pages\) and showed page 1 in (\d+) ms", "Preview did not show page 1", 120)
        first = int(m[1])
        pump(None, 0.5)
        px = shot("preview-page-1")
        if colour(px, 1, box) < 200:
            raise AssertionError(f"page 1 was not drawn ({colour(px, 1, box)} red samples)")
        expect(r"preview: page 2 drawn in \d+ ms at \d+x\d+ ahead", "Preview did not draw page 2 ahead", 120)
        send("sendkey right", 0.1)
        expect(r"preview: page 2 of 6 \(ready\)", "page 2 was not ready when Next was pressed", 5)
        pump(None, 0.5)
        px = shot("preview-page-2")
        if colour(px, 2, box) < 200 or colour(px, 1, box) > 20:
            raise AssertionError(f"Next did not show page 2 at once ({colour(px, 2, box)} green, {colour(px, 1, box)} red samples)")
        pump(r"preview: page 3 drawn in \d+ ms at \d+x\d+ ahead", 60)
        send("sendkey end", 0.1)
        t6 = time.time()
        expect(r"preview: page 6 of 6\r?\n", "End did not turn to page 6 at once", 5)
        send("sendkey left", 0.1)
        expect(r"preview: page 5 of 6", "Preview did not take a key while page 6 was being drawn", 5)
        reacted = time.time() - t6
        if seen(r"preview: page 6 drawn in"):
            raise AssertionError("page 6 was drawn before the next key was handled, so the test page is too light to show that the window stays responsive")
        expect(r"preview: page 5 drawn in \d+ ms", "page 5 was not drawn while page 6 was still being drawn", 60)
        pump(None, 0.5)
        px = shot("preview-page-5-during-6")
        busy = not seen(r"preview: page 6 drawn in")
        if colour(px, 5, box) < 200:
            raise AssertionError(f"page 5 did not show while page 6 was being drawn ({colour(px, 5, box)} purple samples)")
        m = expect(r"preview: page 6 drawn in (\d+) ms at \d+x\d+ ahead", "the heavy page 6 was not drawn ahead", 300)
        heavy = int(m[1])
        send("sendkey right", 0.1)
        expect(r"preview: page 6 of 6 \(ready\)", "page 6 was not ready after it was drawn ahead", 5)
        pump(None, 0.5)
        px = shot("preview-page-6")
        if colour(px, 6, box) < 200:
            raise AssertionError(f"page 6 did not show ({colour(px, 6, box)} cyan samples)")
        for _ in range(7):
            send("sendkey meta_l-equal", 0.08)
        m = expect(r"preview: page 6 detail drawn in (\d+) ms at (\d+)x(\d+)", "zooming in did not draw the visible part sharper", 300)
        detail = int(m[1])
        pump(None, 0.5)
        px = shot("preview-page-6-zoomed")
        inner = (box[0], box[1] + 80, box[2] - 10, box[3] - 40)

        def ink(px):
            found = [(x, y) for y in range(inner[1], inner[3], 2) for x in range(inner[0], inner[2], 2) if max(px(x, y)) < 60]
            if len(found) < 300:
                return None
            return min(p[0] for p in found), min(p[1] for p in found), max(p[0] for p in found), max(p[1] for p in found)
        word = ink(px)
        if word is None or colour(px, 6, box) < 2000:
            raise AssertionError(f"the zoomed page does not show the big word on the cyan block ({word}, {colour(px, 6, box)} cyan samples)")
        send("sendkey meta_l-r", 0.2)
        pump(None, 2)
        turned = ink(shot("preview-page-6-zoomed-turned"))
        if turned is None:
            raise AssertionError("the word was lost when the zoomed page was turned")
        cx, cy = (turned[0] + word[3] + word[0] - turned[1]) / 2, (turned[0] + word[3] - word[0] + turned[1]) / 2
        if abs((turned[2] - turned[0]) - (word[3] - word[1])) > 6 or abs((turned[3] - turned[1]) - (word[2] - word[0])) > 6 or abs(cx - (fx + 150 + (fw - 150) / 2)) > 8:
            raise AssertionError(f"turning the zoomed page put the sharp part in the wrong place (word {word}, turned {turned}, centre {cx:.0f},{cy:.0f})")

        def tries():
            return len(re.findall(rb"preview: page 4 could not be drawn: the page has no size", out))
        if tries() != 1:
            raise AssertionError(f"the broken page 4 was tried {tries()} times while drawing ahead, not once")
        send("sendkey left", 0.3)
        send("sendkey left", 0.3)
        expect(r"preview: page 4 of 6", "Left did not turn to the broken page 4", 10)
        pump(None, 3)
        px = shot("preview-page-4-broken")
        banner = sum(1 for y in range(box[3] - 32, box[3] - 10, 2) for x in range(box[0], box[2], 2) if max(px(x, y)) < 90)
        if tries() != 1 or banner < 100:
            raise AssertionError(f"the broken page 4 was tried {tries()} times, or its error did not show ({banner} dark samples at the foot)")
        send("sendkey right", 0.3)
        expect(r"preview: page 5 of 6", "Right did not leave the broken page", 10)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: preview\.app \(process \d+\) ended with status 0", "Preview did not quit")
        light = [v for k in (1, 2, 3, 5) for v in drawn(k)]
        print(f"\npreview: first open {first} ms; light pages drawn in {', '.join(str(v) for v in light)} ms; heavy page 6 drawn in {heavy} ms; zoomed detail in {detail} ms; a key was handled {reacted:.1f} s into the heavy page{' while it was still being drawn' if busy else ''}")
        print("\nPASS: Preview shows page 1, draws the next page ahead so Next shows it at once, takes keys and draws other pages while a heavy page is still being drawn, draws the visible part sharper when zoomed in, and tries a broken page once and shows its error")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        sys.exit(1)
    finally:
        if mon:
            mon.close()
        proc.kill()
        proc.wait()


if __name__ == "__main__":
    main()
