#!/usr/bin/env python3
import os
import re
import select
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

TIMEOUT = 240
WIDTH, HEIGHT = 1280, 720
NAMES = {"/": "slash", " ": "spc", "-": "minus", ".": "dot", "\n": "ret"}
NONE_TEXT = "settings: no sound output: "
QEMU_NAME = "QEMU USB Audio"


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


def png(ppm, path):
    data = open(ppm, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    raw = b"".join(b"\0" + body[y * w * 3:(y + 1) * w * 3] for y in range(h))

    def chunk(kind, payload):
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))
    return body


def session(qemu, shots, name, device):
    tmp = tempfile.mkdtemp(prefix="bramble-sound-pane-")
    sock_path = os.path.join(tmp, "monitor")
    extra = ["-audiodev", "none,id=snd0", "-device", "usb-audio,audiodev=snd0"] if device else []
    cmd = qemu + extra + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    state = {"out": b"", "mark": 0}
    deadline = time.time() + TIMEOUT
    mon = None

    def pump(until, seconds):
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in state["out"][state["mark"]:]:
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(proc.stdout.fileno(), 65536)
                if not chunk:
                    return False
                state["out"] += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in state["out"][state["mark"]:]

    def send(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        pump(None, wait)

    def expect(text, why, seconds=30):
        if not pump(text, seconds):
            raise AssertionError(f"{name}: {why}: did not see {text!r}")
        state["mark"] = state["out"].index(text.encode(), state["mark"]) + len(text)

    def line_after(text):
        for _ in range(50):
            i = state["out"].rindex(text.encode()) + len(text)
            if b"\n" in state["out"][i:]:
                break
            pump(None, 0.1)
        i = state["out"].rindex(text.encode()) + len(text)
        return state["out"][i:].split(b"\n")[0].decode(errors="replace").strip()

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
        for k in keys("root\n"):
            send(f"sendkey {k}", 0.05)
        expect("desktop: root logged in", "login failed")
        expect("terminal: tab 1 opened", "no Terminal tab after login")
        pump(None, 1.0)
        for k in keys("/System/Applications/settings.app sound\n"):
            send(f"sendkey {k}", 0.05)
        expect("settings: pane Sound", "System Settings did not open at Sound")
        if device:
            expect("settings: sound outputs at ", "the Sound pane listed no outputs")
            hits = line_after("settings: sound outputs at ").split(";")[0].split(",")
            if len(hits) != 2:
                raise AssertionError(f"{name}: expected Automatic and the USB device, found {len(hits)} output rows")
            if NONE_TEXT.encode() in state["out"]:
                raise AssertionError(f"{name}: the no-output message was shown with a device plugged in")
            if not re.search(rb'audio output "QEMU USB Audio", USB Audio Class 1\.0, 2 ch 16-bit at 48000 Hz', state["out"]):
                raise AssertionError(f"{name}: the boot log did not name the UAC1 device, class and format")
        else:
            expect(NONE_TEXT, "the Sound pane did not explain why there is no output")
            text = line_after(NONE_TEXT)
            if "Plug in USB speakers, a USB headset or a USB sound adapter." not in text:
                raise AssertionError(f"{name}: the no-output message does not say what to plug in: {text!r}")
            print(f"\nsound-pane: no-output text: {text}")
        pump(None, 1.5)
        ppm = os.path.join(tmp, name + ".ppm")
        send(f"screendump {ppm}", 0.5)
        for _ in range(60):
            if os.path.exists(ppm) and os.path.getsize(ppm) >= WIDTH * HEIGHT * 3:
                break
            pump(None, 0.1)
        body = png(ppm, os.path.join(shots, name + ".png"))
        if len(set(body[i:i + 3] for i in range(0, len(body), 3 * 997))) < 8:
            raise AssertionError(f"{name}: the screenshot is blank")
    finally:
        if mon:
            try:
                send("quit", 0.3)
            except OSError:
                pass
        proc.kill()
        proc.wait()


def main():
    shots, qemu = sys.argv[1], sys.argv[2:]
    os.makedirs(shots, exist_ok=True)
    session(qemu, shots, "sound-no-output", False)
    session(qemu, shots, "sound-usb-uac1", True)
    print(f"\nPASS: Settings > Sound explains a missing output and lists QEMU's UAC1 device; screenshots in {shots}")


if __name__ == "__main__":
    main()
