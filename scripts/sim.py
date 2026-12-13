#!/usr/bin/env python3
import fnmatch
import glob
import importlib.util
import json
import os
import queue
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

START = 2048
SIZE = 4 << 30
SECTORS = SIZE // 512 - START
ZERO = bytes(1 << 20)


HERE = os.path.dirname(os.path.abspath(__file__))
PACKS = "bramble-packages.cpio"
SHARED = os.path.expanduser("~/Bramble Shared")
SKIP = ["--exclude", "._*", "--exclude", ".DS_Store", "--exclude", ".Trashes", "--exclude", ".fseventsd", "--exclude", ".Spotlight-V100"]


def fat_image(path, label, sectors, fill):
    tmp = tempfile.mkdtemp(prefix="bramble-sim-")
    part = os.path.join(tmp, "part.img")
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", label, "-S", "512", "-s", str(sectors), part], check=True, capture_output=True)
    mnt = os.path.join(tmp, "seed")
    os.makedirs(mnt)
    subprocess.run(["hdiutil", "attach", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        fill(mnt)
    finally:
        subprocess.run(["hdiutil", "detach", mnt], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        with open(part, "rb") as src:
            while chunk := src.read(1 << 20):
                if chunk == ZERO[:len(chunk)]:
                    f.seek(len(chunk), 1)
                else:
                    f.write(chunk)
        f.truncate((START + sectors) * 512)
    os.remove(part)
    os.rmdir(mnt)
    os.rmdir(tmp)


def card(path):
    fat_image(path, "BRAMBLESIM", SECTORS, lambda mnt: os.makedirs(os.path.join(mnt, "bramble", "home")))
    print(f"made a new simulated SD card at {path}")


def grow(path):
    size = os.path.getsize(path)
    if size >= SIZE:
        return
    old = path[:-4] + f"-{size >> 20}MB.img"
    os.replace(path, old)
    tmp = tempfile.mkdtemp(prefix="bramble-sim-")
    src = os.path.join(tmp, "old")
    os.makedirs(src)
    try:
        subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", src, "-imagekey", "diskimage-class=CRawDiskImage", old], check=True, capture_output=True)
        try:
            fat_image(path, "BRAMBLESIM", SECTORS, lambda mnt: subprocess.run(["rsync", "-rt", *SKIP, src + "/", mnt + "/"], check=True))
        finally:
            subprocess.run(["hdiutil", "detach", src], capture_output=True)
    except BaseException:
        if os.path.exists(path):
            os.remove(path)
        os.replace(old, path)
        raise
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"the simulated SD card is now {SIZE >> 30} GB, with everything from the old {size >> 20} MB card; the old card is kept at {old}")


def packages(path, source):
    spec = importlib.util.spec_from_file_location("fatput", os.path.join(HERE, "fatput.py"))
    fp = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fp)
    if fp.same(path, START, PACKS, source):
        return
    fp.remove(path, START, PACKS)
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), path, str(START), source, PACKS], capture_output=True, text=True)
    if done.returncode != 0:
        print(f"the preinstalled packages could not go on the simulated SD card: {done.stdout.strip()}", flush=True)
        return
    print(f"put {PACKS} on the simulated SD card; Bramble installs its packages as it starts, as on a real card", flush=True)


def skipped(name):
    return any(fnmatch.fnmatch(name, pat) for pat in SKIP[1::2])


def listing(folder):
    out = {}
    for root, dirs, files in os.walk(folder):
        dirs[:] = [d for d in dirs if not skipped(d)]
        for name in files:
            if skipped(name):
                continue
            path = os.path.join(root, name)
            try:
                st = os.stat(path)
            except OSError:
                continue
            out[os.path.relpath(path, folder)] = (st.st_size, st.st_mtime_ns)
    return out


def folder_bytes(folder):
    return sum(size for size, _ in listing(folder).values())


class Stick:
    def __init__(self, path):
        self.path = path
        self.seen = {}
        self.mac = {}

    def build(self):
        os.makedirs(SHARED, exist_ok=True)
        self.mac = listing(SHARED)
        mb = max(64, folder_bytes(SHARED) * 6 // 5 // (1 << 20) + 32)

        def fill(mnt):
            subprocess.run(["rsync", "-rt", *SKIP, SHARED + "/", mnt + "/"], check=True)
            self.seen = listing(mnt)

        fat_image(self.path, "SHARED", mb * 2048 - START, fill)

    def bring_back(self):
        tmp = tempfile.mkdtemp(prefix="bramble-sim-")
        mnt = os.path.join(tmp, "back")
        os.makedirs(mnt)
        got = subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, "-imagekey", "diskimage-class=CRawDiskImage", self.path], capture_output=True)
        if got.returncode == 0:
            try:
                now = listing(SHARED)
                for rel, sig in listing(mnt).items():
                    if self.seen.get(rel) == sig or now.get(rel) != self.mac.get(rel):
                        continue
                    dst = os.path.join(SHARED, rel)
                    os.makedirs(os.path.dirname(dst), exist_ok=True)
                    shutil.copy2(os.path.join(mnt, rel), dst)
            finally:
                subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
        os.rmdir(mnt)
        os.rmdir(tmp)


class Qmp:
    def __init__(self, path, proc):
        self.sock = socket.socket(socket.AF_UNIX)
        for _ in range(200):
            if proc.poll() is not None:
                raise OSError("QEMU exited")
            try:
                self.sock.connect(path)
                break
            except OSError:
                time.sleep(0.05)
        else:
            raise OSError("no QMP socket")
        self.file = self.sock.makefile("rb")
        self.replies = queue.Queue()
        self.events = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        self.call("qmp_capabilities")

    def read(self):
        for line in self.file:
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if "event" in msg:
                self.events.put(msg)
            elif "return" in msg or "error" in msg:
                self.replies.put(msg)
        self.replies.put({"error": {"desc": "QMP closed"}})

    def call(self, name, **args):
        self.sock.sendall(json.dumps({"execute": name, "arguments": args}).encode() + b"\n")
        msg = self.replies.get(timeout=30)
        if "error" in msg:
            raise OSError(f"{name}: {msg['error'].get('desc')}")
        return msg["return"]

    def hmp(self, line):
        return self.call("human-monitor-command", **{"command-line": line})

    def wait(self, event, device, seconds):
        end = time.time() + seconds
        while time.time() < end:
            try:
                msg = self.events.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                break
            if msg["event"] == event and msg.get("data", {}).get("device") == device:
                return True
        return False


def plug(qmp, path):
    qmp.hmp(f"drive_add 0 if=none,id=shared,format=raw,file={path}")
    qmp.call("device_add", driver="usb-storage", drive="shared", id="sharedstick")


def watch(qmp, stick, lock, stop, folder):
    known = listing(SHARED)
    count = 0
    while not stop.wait(2):
        now = listing(SHARED)
        if now == known:
            continue
        if stop.wait(1) or listing(SHARED) != now:
            continue
        with lock:
            if stop.is_set():
                return
            try:
                qmp.call("device_del", id="sharedstick")
                qmp.wait("DEVICE_DELETED", "sharedstick", 10)
                try:
                    qmp.hmp("drive_del shared")
                except OSError:
                    pass
                stick.bring_back()
                old = stick.path
                count += 1
                stick.path = os.path.join(folder, f"sim-shared-{count}.img")
                stick.build()
                os.remove(old)
                plug(qmp, stick.path)
            except Exception as e:
                print(f"SHARED drive could not be refreshed: {e}", flush=True)
                return
            known = listing(SHARED)
            print(f"SHARED drive refreshed: {len(stick.seen)} files", flush=True)


def main():
    args = sys.argv[1:]
    packs = None
    if args[:1] == ["--packages"]:
        packs, args = os.path.abspath(args[1]), args[2:]
    sd = os.path.abspath(args[0])
    qemu = args[1:]
    if not os.path.exists(sd):
        card(sd)
    grow(sd)
    if packs and os.path.isfile(packs):
        packages(sd, packs)
    folder = os.path.dirname(sd)
    for old in glob.glob(os.path.join(folder, "sim-shared-*.img")):
        os.remove(old)
    stick = Stick(os.path.join(folder, "sim-shared.img"))
    stick.build()
    print(f"{SHARED} is the SHARED drive in Bramble (/Volumes/SHARED); it follows the folder while the simulator runs")
    print("Bramble simulator: log in as root, password root. Shut Down closes the window. Click in the window to use the mouse; Ctrl+Option+G lets it go.", flush=True)
    tmp = tempfile.mkdtemp(prefix="bramble-sim-")
    sock = os.path.join(tmp, "qmp")
    proc = subprocess.Popen(qemu + ["-qmp", f"unix:{sock},server=on,wait=off", "-drive", f"if=sd,format=raw,file={sd}", "-drive", f"if=none,id=shared,format=raw,file={stick.path}", "-device", "usb-storage,drive=shared,id=sharedstick"])
    lock = threading.Lock()
    stop = threading.Event()
    try:
        qmp = Qmp(sock, proc)
        threading.Thread(target=watch, args=(qmp, stick, lock, stop, folder), daemon=True).start()
    except OSError as e:
        print(f"SHARED drive will not follow the folder: {e}", flush=True)
    while True:
        try:
            status = proc.wait()
            break
        except KeyboardInterrupt:
            continue
    stop.set()
    with lock:
        stick.bring_back()
    shutil.rmtree(tmp, ignore_errors=True)
    sys.exit(status)


if __name__ == "__main__":
    main()
