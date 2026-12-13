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

TIMEOUT = 900
WIDTH, HEIGHT = 1280, 720
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "=": "equal", "_": "shift-minus"}
DOCS = "/System/Library/Documents"
CLIP = "clip.mp4"
CHECKS = {
    "clip.webm": True,
    "clip-av1.mp4": True,
    "tone.mp3": False,
    "tone.flac": False,
    "tone.opus": False,
    "tone.ogg": False,
    "tone.m4a": False,
}


def make(docs):
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        sys.exit("the Player test makes its clips with ffmpeg on this computer; install it (brew install ffmpeg) and run the test again")
    os.makedirs(docs, exist_ok=True)
    base = [ffmpeg, "-hide_banner", "-loglevel", "error", "-y"]

    def video(size, seconds, rate):
        return ["-f", "lavfi", "-i", f"testsrc2=size={size}:rate={rate}:duration={seconds}"]

    def tone(freq, rate, seconds):
        return ["-f", "lavfi", "-i", f"sine=frequency={freq}:sample_rate={rate}:duration={seconds}", "-ac", "2"]

    jobs = [
        (CLIP, video("320x180", 30, 15) + tone(440, 44100, 30) + ["-c:v", "libx264", "-preset", "veryfast", "-g", "15", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-metadata", "title=Test pattern", "-movflags", "+faststart"]),
        ("clip.webm", video("320x180", 2, 15) + tone(660, 48000, 2) + ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "200k", "-c:a", "libopus", "-b:a", "64k"]),
        ("clip-av1.mp4", video("320x176", 2, 15) + tone(550, 48000, 2) + ["-c:v", "libsvtav1", "-preset", "12", "-crf", "45", "-c:a", "aac"]),
        ("tone.mp3", tone(330, 44100, 3) + ["-c:a", "libmp3lame", "-b:a", "128k", "-metadata", "title=Quiet tone", "-metadata", "artist=Bramble test"]),
        ("tone.flac", tone(392, 48000, 3) + ["-c:a", "flac"]),
        ("tone.opus", tone(494, 48000, 3) + ["-c:a", "libopus", "-b:a", "64k"]),
        ("tone.ogg", tone(587, 44100, 3) + ["-c:a", "vorbis", "-strict", "-2"]),
        ("tone.m4a", tone(523, 44100, 3) + ["-c:a", "aac", "-b:a", "96k"]),
    ]
    for name, args in jobs:
        subprocess.run(base + args + [os.path.join(docs, name)], check=True)
    with open(os.path.join(docs, "broken.mp4"), "wb") as f:
        f.write(bytes((i * 7919 + 13) % 251 for i in range(4096)))
    print(f"player-test: made {len(jobs)} clips in {docs}")


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w = int(m[1])
    body = data[m.end():]
    return lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    if sys.argv[1] == "--make":
        make(sys.argv[2])
        return
    shots = sys.argv[1]
    qemu = sys.argv[2:]
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-player-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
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

    def go(x, y):
        send(f"mouse_move {x - pos[0]} {y - pos[1]}", 0.2)
        pos[0], pos[1] = x, y

    def shot(name):
        path = os.path.join(shots, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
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
        return pixels(path)

    def region(px, box, step=3):
        x0, y0, x1, y1 = box
        return [px(x, y) for y in range(y0, y1, step) for x in range(x0, x1, step)]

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
        expect("terminal: tab 1 opened", "no Terminal window after login")
        pump(None, 1)
        type_text("/Applications/player.app --check " + " ".join(f"{DOCS}/{n}" for n in CHECKS) + "\n")
        formats = []
        for name, video in CHECKS.items():
            m = expect(r"player: check " + re.escape(name) + r": (.*?)\r?\n", f"Player did not check {name}", 180)
            line = m[1].decode(errors="replace")
            d = re.search(r"decoded (\d+) frames and (\d+) sound frames", line)
            if not d:
                raise AssertionError(f"{name} could not be decoded: {line}")
            frames, sound = int(d[1]), int(d[2])
            if (video and frames < 5) or sound < 1000:
                raise AssertionError(f"{name} decoded only {frames} frames and {sound} sound frames: {line}")
            formats.append(f"{name} ({line.split(';')[0]})")
        expect(r"desktop: player\.app \(process \d+\) ended with status 0", "the format check did not end cleanly", 30)
        type_text(f"/Applications/player.app {DOCS}/{CLIP}\n")
        start = mark
        m = expect(r"desktop: Player opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Player did not open a window", 60)
        fx, fy, fw, fh = (int(v) for v in m.groups())
        after_window = mark
        mark = start
        expect(r"player: opened clip\.mp4 \(mov, h264 320x180, aac 44100 Hz, 30\.0 s\)", "Player did not open the clip", 60)
        mark = max(mark, after_window)
        m = expect(r"player: showing clip\.mp4 at (\d+)x(\d+)", "Player did not size its window", 30)
        fw, fh = int(m[1]), int(m[2])
        pump(None, 2)
        video_box = (fx + fw // 8, fy + fh // 4, fx + fw * 7 // 8, fy + fh * 3 // 5)
        first = region(shot("player-paused-first-frame"), video_box)
        if sum(1 for p in first if max(p) > 60) < len(first) // 3:
            raise AssertionError("the first frame was not drawn in the window")
        send("sendkey spc", 0.2)
        expect(r"player: playing from 0\.\d+ s", "space did not start playing", 10)
        pump(r"player: controls hidden at", 20)
        go(fx + fw // 2, fy + fh // 2)
        expect(r"player: controls shown at", "moving the mouse did not bring the controls back", 10)
        pump(None, 0.8)
        later = region(shot("player-playing-controls"), video_box)
        changed = sum(1 for a, b in zip(first, later) if max(abs(x - y) for x, y in zip(a, b)) > 40)
        if changed < len(first) // 50:
            raise AssertionError(f"the picture did not change while playing ({changed} of {len(first)} samples changed)")
        bar_y = fy + fh - 40
        bar = region(shot("player-playing-controls-bar"), (fx + fw // 4, bar_y - 20, fx + fw * 3 // 4, bar_y + 20), 2)
        light = sum(1 for p in bar if min(p) > 200)
        if light < 8:
            raise AssertionError(f"no light control glyphs in the floating bar ({light} light samples)")
        go(fx + fw // 2 + 30, fy + fh // 3)
        expect(r"player: controls hidden at", "the controls did not fade after the mouse stopped", 10)
        pump(None, 0.4)
        faded = region(shot("player-playing-faded"), (fx + fw // 4, bar_y - 20, fx + fw * 3 // 4, bar_y + 20), 2)
        still = sum(1 for a, b in zip(bar, faded) if a == b)
        if still > len(bar) * 9 // 10:
            raise AssertionError("the control bar looks the same after it should have faded")
        send("sendkey right", 0.2)
        m = expect(r"player: seeked to (\d+\.\d+) s", "the right arrow did not skip ahead while playing", 10)
        target = float(m[1])
        pump(None, 2.5)
        send("sendkey spc", 0.2)
        m = expect(r"player: paused at (\d+\.\d+) s after (\d+) frames shown, (\d+) sound frames written to /dev/dsp", "space did not pause", 10)
        at, frames, sound = float(m[1]), int(m[2]), int(m[3])
        if at < target or at > 30.01:
            raise AssertionError(f"paused at {at:.2f} s, not after the seek to {target:.2f} s")
        if frames < 10:
            raise AssertionError(f"only {frames} frames were shown while playing")
        if sound < 44100:
            raise AssertionError(f"only {sound} sound frames were written to /dev/dsp")
        pump(None, 1.0)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: player\.app \(process \d+\) ended with status 0", "Player did not quit", 20)
        type_text(f"/Applications/player.app {DOCS}/tone.mp3\n")
        expect(r"player: opened tone\.mp3 \(mp3, no video, mp3 44100 Hz", "Player did not open the MP3", 30)
        pump(r"player: showing tone\.mp3", 10)
        pump(None, 1.5)
        shot("player-audio")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: player\.app \(process \d+\) ended with status 0", "Player did not quit after the MP3", 20)
        type_text(f"/Applications/player.app {DOCS}/broken.mp4\n")
        expect(r"player: broken\.mp4 could not be opened: ", "a broken file did not give a reason", 30)
        pump(None, 1.5)
        shot("player-broken")
        send("sendkey ret", 0.5)
        expect(r"player: showing the open panel", "dismissing the error did not show the open panel", 10)
        pump(None, 1.5)
        shot("player-open-panel")
        send("sendkey esc", 0.5)
        expect(r"desktop: player\.app \(process \d+\) ended with status 0", "Player did not quit after the open panel was cancelled", 20)
        print("\nformats decoded: " + "; ".join(formats))
        print(f"\nPASS: Player decoded {len(CHECKS)} other formats, opened the H.264/AAC clip, drew its first frame, played with the picture changing, hid its controls after 2 s and showed them on a mouse move, skipped ahead to {target:.2f} s with the right arrow, and paused at {at:.2f} s after {frames} frames and {sound} sound frames written to /dev/dsp")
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
