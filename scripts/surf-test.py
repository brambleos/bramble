#!/usr/bin/env python3
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

TIMEOUT = 420
WIDTH, HEIGHT = 1280, 720
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", ";": "semicolon"}
APP = "/Applications/surftest.app"
OPENED = r"desktop: Surface Test opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)\r?\n"
ENDED = r"desktop: surftest\.app \(process \d+\) ended with status (-?\d+)\r?\n"
MARKS = [(255, 0, 255), (0, 255, 255), (255, 255, 0), (0, 255, 0)]


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def red(c):
    return c[0] > 180 and c[1] < 60 and c[2] < 60


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-surf-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    report = []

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

    def type_text(text):
        for c in text:
            send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.06)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        for _ in range(3):
            send(f"screendump {path}", 0.3)
            for _ in range(150):
                if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                    break
                pump(None, 0.05)
            if os.path.exists(path):
                break
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}")
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        return pixels(path)

    def stats(why):
        type_text("desktop stats\n")
        m = expect(r"desktop: (\d+) frames in [^\r\n]*\r?\n((?:[^\r\n]*\r?\n){6})", why)
        text = m.group(0).decode(errors="replace")
        heap = re.search(r"kernel heap ([\d.]+) MB", text)
        return text, float(heap.group(1)) if heap else 0.0

    def bench(copy):
        type_text("desktop stats reset\n")
        expect("desktop: stats reset", "the stats did not reset")
        pump(None, 0.5)
        type_text(f"{APP} bench 8{' --copy' if copy else ''}\n")
        expect(OPENED, "the bench window did not open")
        step = 6
        until = time.time() + 7.5
        while time.time() < until:
            send(f"mouse_move {step} 0", 0.1)
            step = -step
        m = expect(r"surftest: bench (\d+) frames in ([\d.]+) s, ([\d.]+) fps, (shared|copied)", "the bench did not finish", 20)
        assert m.group(4).decode() == ("copied" if copy else "shared"), f"the bench presented {m.group(4).decode()}"
        expect(ENDED, "the bench did not end")
        pump(None, 1)
        text, _ = stats("no stats after the bench")
        report.append(f"bench, {'copied' if copy else 'shared'}: {m.group(3).decode()} fps\n{text}")
        return text

    def window_reds(x, y, w, h, title_h):
        _, _, at = shot("tear")
        return sum(1 for py in range(y + title_h, y + h - 4, 3) for px in range(x + 4, x + w - 4, 3) if red(at(px, py)))

    def tear(single):
        type_text(f"{APP} tear 10{' --single' if single else ''}\n")
        _, x, y, w, h = (int(v) for v in expect(OPENED, "the tear window did not open").groups())
        title_h = h - 240
        pump(None, 1.5)
        counts = [window_reds(x, y, w, h, title_h) for _ in range(10)]
        m = expect(r"surftest: tear (\d+) frames, (\d+) redraws", "the tear app did not finish", 20)
        assert int(m.group(2)) > 100, f"the title thread redrew the window only {m.group(2).decode()} times"
        report.append(f"tear, {'one buffer' if single else 'two buffers'}: {m.group(1).decode()} frames, {m.group(2).decode()} redraws in between, red pixels in screenshots {counts}")
        expect(ENDED, "the tear app did not end")
        pump(None, 0.8)
        return counts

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
        pump(None, 1.5)
        _, heap_before = stats("no stats after login")

        copied = bench(True)
        shared = bench(False)
        assert re.search(r"window presents: \d+ from shared surfaces, 0 copied", shared), "the shared bench still copied pixels"

        clean = tear(False)
        print(f"\nred pixels with two buffers: {clean}")
        assert sum(clean) == 0, f"a half-drawn frame reached the screen: {clean}"
        torn = tear(True)
        print(f"\nred pixels drawing into the shown buffer: {torn}")
        assert sum(1 for c in torn if c) >= 2, f"the tearing check cannot see tearing: {torn}"

        type_text(f"{APP} resize 5 4\n")
        expect(OPENED, "the resize window did not open")
        sizes = []
        for i in range(5):
            m = expect(r"surftest: size (\d+)x(\d+) (shared|copied)", f"no frame after zoom {i + 1}", 20)
            assert m.group(3) == b"shared", f"zoom {i + 1} fell back to copying"
            sizes.append((int(m.group(1)), int(m.group(2))))
        assert len(set(sizes)) == 2, f"zooming did not switch between two sizes: {sizes}"
        pump(None, 1.2)
        width, height, at = shot("resize")
        found = []
        for colour in MARKS:
            spots = [(px, py) for py in range(0, height, 2) for px in range(0, width, 2) if at(px, py) == colour]
            assert spots, f"marker {colour} is not on screen"
            assert len(spots) >= 40, f"marker {colour} is too small: {len(spots)} pixels"
            xs, ys = sorted(p[0] for p in spots), sorted(p[1] for p in spots)
            found.append((xs[len(xs) // 2], ys[len(ys) // 2]))
        w, h = sizes[-1]
        span = (found[3][0] - found[0][0] + 24, found[3][1] - found[0][1] + 24)
        print(f"\nzoomed to {w}x{h}; markers span {span[0]:.0f}x{span[1]:.0f}")
        assert abs(span[0] - w) <= 8 and abs(span[1] - h) <= 8, f"the zoomed window shows {span}, not {w}x{h}"
        expect(ENDED, "the resize app did not end", 20)
        pump(None, 0.8)

        type_text(f"{APP} misuse\n")
        expect(OPENED, "the misuse window did not open")
        m = expect(r"surftest: misuse (all ok|FAILED)", "the misuse checks did not finish")
        assert m.group(1) == b"all ok", "the kernel accepted a bad shared surface call"
        expect(ENDED, "the misuse app did not end")
        pump(None, 0.8)

        type_text(f"{APP} crash\n")
        expect(OPENED, "the crash window did not open")
        expect(r"surftest\.app crashed: data abort writing 0x8 ", "the app did not crash where it should, halfway through a frame")
        m = expect(ENDED, "the crashed app was not cleaned up")
        assert m.group(1) != b"0", "the crash ended with status 0"
        pump(None, 1)

        type_text(f"{APP} many 8 6; {APP} many 8 6\n")
        for i in range(16):
            expect(OPENED, f"window {i + 1} of 16 did not open", 40)
        pump(None, 2)
        shot("many")
        finished, ended = 0, 0
        while finished < 2 or ended < 2:
            m = expect(r"surftest: many 8 windows, (\d+) rounds, (\d) shared|" + ENDED, "the many-window apps did not finish and end", 30)
            if m.group(2) is None:
                ended += 1
                continue
            assert m.group(2) == b"8", f"only {m.group(2).decode()} of 8 windows used shared surfaces"
            finished += 1
        pump(None, 2)
        text, heap_after = stats("no stats at the end")
        report.append(f"end\n{text}")
        print(f"\nkernel heap {heap_before} MB after login, {heap_after} MB after every test window closed")
        assert heap_after <= heap_before + 3.0, f"the kernel heap grew from {heap_before} MB to {heap_after} MB"
        assert b"panic" not in out.lower(), "the kernel panicked"
        bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", out)
        assert not bad, "the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace")
        if os.environ.get("BRAMBLE_SHOTS"):
            open(os.path.join(os.environ["BRAMBLE_SHOTS"], "surf-stats.txt"), "w").write("\n".join(report))
        print("\n" + "\n".join(report))
        print("PASS: copied and shared benches, no half-drawn frames with two buffers (and the check sees them with one), zoom reallocates the surface, bad calls refused, a crash mid-frame, 16 windows in two apps, kernel heap back after")
        return 0
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        if mon:
            mon.close()
        if proc.poll() is None:
            proc.kill()
            proc.wait()


if __name__ == "__main__":
    sys.exit(main())
