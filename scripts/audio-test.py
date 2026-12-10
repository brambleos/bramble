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
    print(f"\naudio: {len(d) / RATE:.2f} s recorded, left and right differ by at most {np.max(np.abs(left - right)):.4f}")
    found = bursts(left)
    for i, (a, b) in enumerate(found):
        seg = left[a:b]
        top = peaks(seg, 2)
        print(f"audio: burst {i + 1} at {a / RATE:.2f} s, {(b - a) / RATE:.3f} s long, {top[0][0]:.0f} Hz, rms {np.sqrt(np.mean(seg ** 2)):.4f}, peak {np.max(np.abs(seg)):.4f}, longest hole {holes(seg)} samples")
    return left, right, found


def check(left, right, found):
    if len(found) != 6:
        fail(f"expected 6 sounds (1 kHz WAV, 440 Hz, quieter 440 Hz, 523 + 784 Hz, 880 Hz mono WAV, alert), found {len(found)}")
    if np.max(np.abs(left - right)) > 0.01:
        fail("left and right differ, though every sound was centred")
    seg = [left[a:b] for a, b in found]
    length = [(b - a) / RATE for a, b in found]
    rms = [float(np.sqrt(np.mean(s ** 2))) for s in seg]
    top = [peaks(s, 2) for s in seg]

    def near(v, want, tol, what):
        if abs(v - want) > tol:
            fail(f"{what}: {v:.3f}, expected {want} ± {tol}")

    scale = float(np.max(np.abs(seg[0]))) / 0.5
    if not 0.9 < scale < 1.02:
        fail(f"QEMU played the full-volume WAV at {scale:.3f} of its level")
    near(top[0][0][0], 1000, 5, "WAV at 44.1 kHz: frequency")
    near(length[0], 0.5, 0.03, "WAV at 44.1 kHz: seconds")
    near(top[1][0][0], 440, 3, "tone 440: frequency")
    near(length[1], 1.0, 0.03, "tone 440: seconds")
    near(rms[1] / scale, 0.5 / math.sqrt(2), 0.01, "tone 440 at full volume: rms")
    near(top[2][0][0], 440, 3, "tone 440 at half volume: frequency")
    near(rms[2] / rms[1], 0.25, 0.02, "half volume (gain is volume squared): level ratio")
    pair = sorted(f for f, _ in top[3])
    near(pair[0], 523, 3, "two streams: lower tone")
    near(pair[1], 784, 3, "two streams: upper tone")
    near(top[3][1][1] / top[3][0][1], 1.0, 0.15, "two streams: balance")
    near(length[3], 1.0, 0.03, "two streams: seconds")
    near(np.max(np.abs(seg[3])) / scale, 0.5, 0.02, "two streams: peak of the sum")
    near(top[4][0][0], 880, 4, "mono WAV at 22.05 kHz: frequency")
    near(length[4], 0.6, 0.03, "mono WAV at 22.05 kHz: seconds")
    if not 0.3 < length[5] < 3.0 or rms[5] < 0.01:
        fail(f"the alert sound is {length[5]:.2f} s long with rms {rms[5]:.4f}")
    for i, s in enumerate(seg[:5]):
        if holes(s[int(0.02 * RATE) : -int(0.02 * RATE)]) > 48:
            fail(f"sound {i + 1} has a gap of {holes(s)} samples: the stream ran dry")
    fr, f = spectrum(left[found[2][1] : found[3][0]])
    band = (fr > 640) & (fr < 680)
    if f[band].max(initial=0) > 1.0:
        fail("the 660 Hz tone played while muted was heard")
    return length, rms, scale


def main():
    tone, work, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(os.path.join(work, "apps"))
    os.makedirs(os.path.join(work, "docs"))
    shutil.copy(tone, os.path.join(work, "apps", "tone.app"))
    wav(os.path.join(work, "docs", "a1k.wav"), 44_100, 2, 1000, 0.5, 0.5)
    wav(os.path.join(work, "docs", "a880.wav"), 22_050, 1, 880, 0.6, 0.5)
    cpio = os.path.join(work, "audio.cpio")
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    subprocess.run([sys.executable, "-I", os.path.join(root, "scripts", "mkcpio.py"), cpio, f"apps={work}/apps", f"docs={work}/docs"], check=True)
    out = os.path.join(work, "out.wav")
    tmp = tempfile.mkdtemp(prefix="bramble-audio-")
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
    g = Guest(cmd, sock)
    try:
        if not g.wait(rb"bramble login: ", 120):
            fail("no login prompt")
        for want in (rb'audio output "QEMU USB Audio"', rb"sound: output is QEMU USB Audio at 48000 Hz"):
            if not g.wait(want, 20):
                fail(f"the boot log has no {want.decode()!r}")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 20):
            fail("root could not log in over serial")
        g.run("sound volume 100", ["volume 100%"])
        g.run("sound status", ["QEMU USB Audio"])
        steps = [
            (f"play {DOCS}/a1k.wav", [f"{DOCS}/a1k.wav: 44100 Hz, stereo, 16-bit, 0.50 s"]),
            ("tone.app 440 1", ["tone: done"]),
            ("sound volume 50", ["volume 50%"]),
            ("tone.app 440 1", ["tone: done"]),
            ("sound mute", ["muted"]),
            ("tone.app 660 1", ["tone: done"]),
            ("sound unmute", []),
            ("sound volume 100", ["volume 100%"]),
            ("tone.app 523+784 1", ["tone: 523 Hz + 784 Hz for 1 s", "tone: done"]),
            (f"aplay {DOCS}/a880.wav", [f"{DOCS}/a880.wav: 22050 Hz, mono, 16-bit, 0.60 s"]),
            ("tone.app --alert", ["tone: alert sent"]),
        ]
        for command, expect in steps:
            g.run(command, expect)
            time.sleep(0.3)
        time.sleep(2.0)
        g.key("audiomute", "input: mute key, sound muted")
        g.key("audiomute", "input: mute key, sound on")
        g.key("volumedown", "input: volume key, volume 94%")
        g.key("volumeup", "input: volume key, volume 100%")
        g.run("sound volume 75", ["volume 75%"])
        start = len(g.out)
        g.send("poweroff\r")
        if not g.wait(rb"Shutting down", 20, start):
            fail("poweroff did not start")
    finally:
        g.close()
        shutil.rmtree(tmp, ignore_errors=True)
    left, right, found = analyse(out)
    length, rms, scale = check(left, right, found)
    print(
        f"\nPASS: QEMU usb-audio recorded every sound: a 44.1 kHz WAV resampled to 48 kHz (1000 Hz, {length[0]:.2f} s), tone.app at 440 Hz ({length[1]:.2f} s), "
        f"half volume at {rms[2] / rms[1]:.3f} of the level, nothing while muted, two streams mixed (523 + 784 Hz), a 22.05 kHz mono WAV (880 Hz), the alert, "
        f"and the mute and volume keys; QEMU's device plays 0 dB at {scale:.3f} of full scale"
    )


if __name__ == "__main__":
    main()
