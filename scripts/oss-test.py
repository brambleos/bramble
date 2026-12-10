#!/usr/bin/env python3
import math
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

import numpy as np

TIMEOUT = 600
PROMPT = b"root@bramble:~# "
RATE = 48_000
DOCS = "/System/Library/Documents"


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def wav(path, rate, channels, freq, seconds, level):
    n = int(rate * seconds)
    t = np.arange(n) / rate
    fade = np.minimum(1.0, np.minimum(t, seconds - t) / 0.005)
    x = np.round(level * fade * np.sin(2 * math.pi * freq * t) * 32767).astype("<i2")
    data = np.repeat(x, channels).tobytes()
    head = b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, channels, rate, rate * channels * 2, channels * 2, 16)
    with open(path, "wb") as f:
        f.write(head + b"data" + struct.pack("<I", len(data)) + data)


class Guest:
    def __init__(self, cmd, sock):
        self.sock = sock
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT

    def read(self, seconds):
        r, _, _ = select.select([self.proc.stdout], [], [], seconds)
        if not r:
            return True
        chunk = os.read(self.proc.stdout.fileno(), 65536)
        if not chunk:
            return False
        self.out += chunk
        sys.stdout.write(chunk.decode(errors="replace"))
        sys.stdout.flush()
        return True

    def wait(self, pattern, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while True:
            m = re.compile(pattern).search(self.out, since)
            if m or time.time() >= end or not self.read(0.05):
                return m

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect=(), seconds=60):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        m = self.wait(rb"end (\d+)\r\n", seconds, start)
        if not m:
            fail(f"'{command}' did not finish within {seconds} s")
        if not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"no prompt after '{command}'")
        text = self.out[start:].decode(errors="replace")
        for e in expect:
            if e not in text:
                fail(f"'{command}' did not print {e!r}")
        if m.group(1) != b"0":
            fail(f"'{command}' ended with {m.group(1).decode()}")
        return text

    def key(self, name, expect):
        start = len(self.out)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.connect(self.sock)
            s.sendall(f"sendkey {name}\n".encode())
            time.sleep(0.3)
        if not self.wait(re.escape(expect.encode()), 10, start):
            fail(f"the {name} key did not print {expect!r}")

    def close(self):
        if self.proc.poll() is None:
            try:
                self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def bursts(x, floor=0.003, gap=0.03):
    loud = np.flatnonzero(np.abs(x) > floor)
    if len(loud) == 0:
        return []
    breaks = np.flatnonzero(np.diff(loud) > gap * RATE)
    starts = np.concatenate(([loud[0]], loud[breaks + 1]))
    ends = np.concatenate((loud[breaks], [loud[-1]]))
    return [(int(a), int(b) + 1) for a, b in zip(starts, ends) if b - a > 0.05 * RATE]


def spectrum(seg):
    f = np.abs(np.fft.rfft(seg * np.hanning(len(seg))))
    return np.fft.rfftfreq(len(seg), 1 / RATE), f


def peaks(seg, n):
    fr, f = spectrum(seg)
    out = []
    f = f.copy()
    for _ in range(n):
        i = int(np.argmax(f))
        out.append((float(fr[i]), float(f[i])))
        lo, hi = max(0, i - 40), i + 40
        f[lo:hi] = 0
    return out


def holes(seg):
    quiet = np.abs(seg) < 1e-4
    run = longest = 0
    for q in quiet:
        run = run + 1 if q else 0
        longest = max(longest, run)
    return longest


def band_seconds(seg, freq, width=60, hop=0.01):
    n = int(0.02 * RATE)
    step = int(hop * RATE)
    count = 0
    for at in range(0, max(0, len(seg) - n), step):
        fr, f = spectrum(seg[at : at + n])
        band = (fr > freq - width) & (fr < freq + width)
        if f[band].max(initial=0) > 0.2 * f.max(initial=1e-9) and f.max() > 1.0:
            count += 1
    return count * hop


def analyse(path):
    raw = open(path, "rb").read()
    if raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        fail(f"{path} is not a WAV file")
    channels = struct.unpack("<H", raw[22:24])[0]
    rate = struct.unpack("<I", raw[24:28])[0]
    if (rate, channels) != (RATE, 2):
        fail(f"QEMU wrote {rate} Hz {channels} channel audio, expected {RATE} Hz stereo")
    body = raw[44 : 44 + (len(raw) - 44) // 4 * 4]
    d = np.frombuffer(body, dtype="<i2").reshape(-1, 2).astype(float) / 32768
    left, right = d[:, 0], d[:, 1]
    mono = (left + right) / 2
    print(f"\noss: {len(d) / RATE:.2f} s recorded")
    found = bursts(np.maximum(np.abs(left), np.abs(right)))
    for i, (a, b) in enumerate(found):
        l, r = left[a:b], right[a:b]
        print(
            f"oss: burst {i + 1} at {a / RATE:.2f} s, {(b - a) / RATE:.3f} s long, left {peaks(l, 1)[0][0]:.0f} Hz rms {np.sqrt(np.mean(l ** 2)):.4f}, "
            f"right {peaks(r, 1)[0][0]:.0f} Hz rms {np.sqrt(np.mean(r ** 2)):.4f}, longest hole {holes(mono[a:b])} samples"
        )
    return left, right, found


def check(left, right, found, steps):
    if len(found) != len(steps):
        fail(f"expected {len(steps)} sounds ({', '.join(s['what'] for s in steps)}), found {len(found)}")

    def near(v, want, tol, what):
        if abs(v - want) > tol:
            fail(f"{what}: {v:.3f}, expected {want} ± {tol}")

    def rms(x):
        return float(np.sqrt(np.mean(x ** 2)))

    a, b = found[0]
    scale = float(np.max(np.abs(left[a:b]))) / 0.5
    if not 0.9 < scale < 1.02:
        fail(f"QEMU played the first tone at {scale:.3f} of its level")
    full = 0.5 / math.sqrt(2) * scale
    report = []
    for (a, b), s in zip(found, steps):
        what = s["what"]
        l, r = left[a:b], right[a:b]
        length = (b - a) / RATE
        lo, hi = s["length"]
        if not lo <= length <= hi:
            fail(f"{what}: {length:.3f} s long, expected {lo} to {hi} s")
        want_l, want_r = s["freqs"]
        if isinstance(want_l, tuple):
            for side, x in (("left", l), ("right", r)):
                pair = sorted(f for f, _ in peaks(x, 2))
                near(pair[0], want_l[0], 4, f"{what}: lower tone on the {side}")
                near(pair[1], want_l[1], 4, f"{what}: upper tone on the {side}")
                top = peaks(x, 2)
                near(top[1][1] / top[0][1], 1.0, 0.2, f"{what}: balance on the {side}")
        else:
            near(peaks(l, 1)[0][0], want_l, 4, f"{what}: left frequency")
            near(peaks(r, 1)[0][0], want_r, 4, f"{what}: right frequency")
        if "level" in s:
            edge = int(0.03 * RATE)
            near(rms(l[edge:-edge]) / full, s["level"], 0.03, f"{what}: level")
        if s.get("whole", True):
            edge = int(0.02 * RATE)
            mono = (l + r) / 2
            if holes(mono[edge:-edge]) > 48:
                fail(f"{what}: a gap of {holes(mono[edge:-edge])} samples, so the stream ran dry")
        if "not" in s:
            spent = band_seconds((l + r) / 2, s["not"])
            if spent > 0.12:
                fail(f"{what}: {s['not']} Hz was heard for {spent:.2f} s after it was reset away")
        report.append(f"{what} {length:.2f} s")
    return scale, report


def main():
    tool, mpg123, ffmpeg, work, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5:]
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(os.path.join(work, "apps"))
    os.makedirs(os.path.join(work, "docs"))
    shutil.copy(tool, os.path.join(work, "apps", "osstone.app"))
    shutil.copy(mpg123, os.path.join(work, "apps", "mpg123.app"))
    have_ffmpeg = os.path.exists(ffmpeg) and shutil.which("ffmpeg") is not None
    if have_ffmpeg:
        shutil.copy(ffmpeg, os.path.join(work, "apps", "ffmpeg.app"))
    if not shutil.which("ffmpeg"):
        fail("the MP3 test file is made with ffmpeg on the host; install it first")
    wav(os.path.join(work, "tone740.wav"), 44_100, 1, 740, 1.0, 0.5)
    made = subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-v", "error", "-y", "-i", os.path.join(work, "tone740.wav"), "-c:a", "libmp3lame", "-b:a", "128k", os.path.join(work, "docs", "tone740.mp3")], capture_output=True)
    if made.returncode != 0:
        fail(f"the host ffmpeg could not make an MP3: {made.stderr.decode(errors='replace')}")
    decoded = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-i", os.path.join(work, "docs", "tone740.mp3"), "-f", "s16le", "-ac", "1", "-"], capture_output=True, check=True).stdout
    x = np.frombuffer(decoded, dtype="<i2").astype(float) / 32768
    loud = np.flatnonzero(np.abs(x) > 0.003)
    edge = int(0.03 * 44_100)
    mp3_level = float(np.sqrt(np.mean(x[loud[0] + edge : loud[-1] - edge] ** 2))) / (0.5 / math.sqrt(2))
    wav(os.path.join(work, "docs", "tone1320.wav"), 48_000, 2, 1320, 0.6, 0.5)
    cpio = os.path.join(work, "oss.cpio")
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    subprocess.run([sys.executable, "-I", os.path.join(root, "scripts", "mkcpio.py"), cpio, f"apps={work}/apps", f"docs={work}/docs"], check=True)
    out = os.path.join(work, "out.wav")
    tmp = tempfile.mkdtemp(prefix="bramble-oss-")
    sock = os.path.join(tmp, "monitor")
    virt = any(a.startswith("virt") for a in qemu)
    bus = ",bus=usb-bus.0,port=3" if virt else ""
    initrd = "0x58000000" if virt else "0x20000000"
    cmd = qemu + [
        "-audiodev", f"wav,id=snd0,path={out},out.frequency={RATE},out.channels=2,out.format=s16",
        "-device", f"usb-audio,audiodev=snd0{bus}",
        "-device", f"loader,file={cpio},addr={initrd},force-raw=on",
        "-monitor", f"unix:{sock},server,nowait",
    ]
    steps = []
    g = Guest(cmd, sock)
    try:
        if not g.wait(rb"bramble login: ", 120):
            fail("no login prompt")
        if not g.wait(rb"sound: output is QEMU USB Audio at 48000 Hz", 20):
            fail("the boot log does not say sound goes to QEMU USB Audio")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 20):
            fail("root could not log in over serial")
        g.run("sound volume 100", ["volume 100%"])
        g.run("ls /dev", ["dsp", "mixer"])

        def play(command, expect, what, freqs, length, settle=0.3, **extra):
            g.run(command, expect)
            steps.append({"what": what, "freqs": freqs, "length": length, **extra})
            time.sleep(settle)

        play("osstone -r 44100 -c 1 1000 0.5", ["44100 Hz, 1 ch, format 0x10", "osstone: done"], "44.1 kHz mono", (1000, 1000), (0.47, 0.56), level=1.0)
        play("osstone -r 44100 -c 2 440:660 0.5", ["44100 Hz, 2 ch", "440 Hz + 660 Hz", "osstone: done"], "44.1 kHz stereo", (440, 660), (0.47, 0.56))
        play("osstone -r 48000 -c 1 -f u8 880 0.5", ["48000 Hz, 1 ch, format 0x8", "osstone: done"], "48 kHz mono 8-bit", (880, 880), (0.47, 0.56))
        play("osstone -r 48000 -c 2 -f s16be 523:784 0.5", ["48000 Hz, 2 ch, format 0x20", "osstone: done"], "48 kHz stereo big-endian", (523, 784), (0.47, 0.56), level=1.0)
        play("osstone -n -F 0x0008000c -r 48000 -c 2 330 1.5", ["EAGAIN, woken by poll", "osstone: done"], "non-blocking with poll, select and epoll", (330, 330), (1.46, 1.58), level=1.0)
        play("osstone -R -r 48000 -c 2 1200 0.4", ["osstone: reset dropped", "osstone: done"], "reset, then a new tone", (1200, 1200), (0.37, 0.56), whole=False, **{"not": 1500})
        play("osstone --two 600 900 1", ["osstone: two players done"], "two programs at once", ((600, 900), None), (0.97, 1.15))
        play(f"mpg123 -q -o oss {DOCS}/tone740.mp3", [], "mpg123 -o oss", (740, 740), (0.95, 1.08), settle=1.2, level=mp3_level)
        g.run("osstone --mixer volume 50", ["mixer: volume 50:50 pcm 50:50 mute 0", "Bramble mixer"])
        g.run("sound volume", ["50"])
        play("osstone 440 0.5", ["osstone: done"], "mixer volume 50", (440, 440), (0.47, 0.56), level=0.25)
        g.key("volumeup", "input: volume key, volume 56%")
        g.run("osstone --mixer", ["mixer: volume 56:56 pcm 56:56 mute 0"])
        g.key("audiomute", "input: mute key, sound muted")
        g.run("osstone --mixer", ["mixer: volume 0:0 pcm 0:0 mute 1"])
        g.run("osstone 660 0.5", ["osstone: done"])
        time.sleep(0.3)
        g.key("audiomute", "input: mute key, sound on")
        g.run("osstone --mixer pcm 100", ["mixer: volume 100:100 pcm 100:100 mute 0"])
        g.run("sound volume", ["100"])
        play("osstone -v 50 550 0.5", ["osstone: done"], "this program at volume 50", (550, 550), (0.47, 0.56), level=0.25)
        if have_ffmpeg:
            play(f"ffmpeg -nostdin -hide_banner -loglevel error -i {DOCS}/tone1320.wav -f oss /dev/dsp", [], "ffmpeg -f oss", (1320, 1320), (0.57, 0.68), settle=1.2, level=1.0)
        time.sleep(1.5)
        start = len(g.out)
        g.send("poweroff\r")
        if not g.wait(rb"Shutting down", 20, start):
            fail("poweroff did not start")
    finally:
        g.close()
        shutil.rmtree(tmp, ignore_errors=True)
    left, right, found = analyse(out)
    scale, report = check(left, right, found, steps)
    at = next(i for i, s in enumerate(steps) if s["what"] == "mixer volume 50")
    fr, f = spectrum((left + right)[found[at][1] : found[at + 1][0]] / 2)
    band = (fr > 640) & (fr < 680)
    if f[band].max(initial=0) > 1.0:
        fail("the 660 Hz tone played while muted was heard")
    print(
        f"\nPASS: QEMU usb-audio recorded every /dev/dsp sound ({'; '.join(report)}), nothing while muted, and the mixer followed "
        f"SOUND_MIXER_WRITE_VOLUME, the volume and mute keys and SOUND_MIXER_WRITE_PCM; QEMU's device plays 0 dB at {scale:.3f} of full scale"
        + ("" if have_ffmpeg else "; ffmpeg was not built, so ffmpeg -f oss was not tried")
    )


if __name__ == "__main__":
    main()
