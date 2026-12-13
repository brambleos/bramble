#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)
at.TIMEOUT = 600

BIG = 300 * 1024
START = 2048
SECTORS = 522240
VOLUMES = [("fat", "MS-DOS FAT32", "FIOFAT"), ("exfat", "ExFAT", "FIOEX")]


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def image(path, fs, label):
    dmg = path + ".dmg"
    stem = path + ".raw"
    r = subprocess.run(["hdiutil", "create", "-size", "64m", "-fs", fs, "-layout", "MBRSPUD", "-volname", label, "-o", dmg], capture_output=True, text=True)
    if r.returncode != 0:
        fail(f"hdiutil create {fs}: {r.stderr or r.stdout}")
    r = subprocess.run(["hdiutil", "convert", dmg, "-format", "UDTO", "-o", stem], capture_output=True, text=True)
    os.remove(dmg)
    if r.returncode != 0:
        fail(f"hdiutil convert {fs}: {r.stderr or r.stdout}")
    os.rename(stem + ".cdr", path)


def sd_card(path, sectors=SECTORS):
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(sectors), part], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        with open(part, "rb") as p:
            f.write(p.read())
        f.truncate(max(256 << 20, 1 << ((START + sectors) * 512 - 1).bit_length()))
    os.remove(part)


class Sink:
    def __init__(self):
        self.sock = socket.socket()
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(4)
        self.port = self.sock.getsockname()[1]
        self.got = []
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            try:
                c, _ = self.sock.accept()
            except OSError:
                return
            data = b""
            c.settimeout(60)
            try:
                while True:
                    chunk = c.recv(65536)
                    if not chunk:
                        break
                    data += chunk
                c.sendall(b"k")
            except OSError:
                pass
            c.close()
            self.got.append(data)


def expected_source():
    return bytes(((i * 31 + (i >> 8) * 7 + 5) & 0xFF) for i in range(BIG))


def run_fileio(g, args, kind, seconds=300):
    text, status = g.run(f"fileio {args}", seconds)
    bad = [l for l in text.splitlines() if l.startswith("BAD")]
    oks = [l for l in text.splitlines() if l.startswith("ok ")]
    if bad or status != 0 or f"fileio {kind}: all ok" not in text:
        fail(f"fileio on {kind} ended with {status}: {bad or text[-400:]!r}")
    return len(oks)


def login(g):
    if not g.wait(rb"bramble login: ", 300, 0):
        fail("no login prompt")
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(re.escape(at.PROMPT), 30, 0):
        fail("root could not log in over serial")


def pi3(tmp, cpio, initrd, qemu):
    sd = os.path.join(tmp, "sd.img")
    sd_card(sd)
    g = at.Guest(qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-device", f"loader,file={cpio},addr={initrd},force-raw=on"])
    results = []
    try:
        if not g.wait(rb"making bramble/system.bfs", 300, 0):
            fail("the card did not get a store")
        login(g)
        g.check("df /root", ["mmc0"], 0)
        t = time.time()
        n = run_fileio(g, "/root/fileio bfs", "bfs", 600)
        results.append(f"bfs store on the SD card: {n} checks in {time.time() - t:.0f} s")
    finally:
        g.close()
    return results


def main():
    board, work, initrd, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    for name in ("fileio.app", "fwatch.app"):
        if not os.path.isfile(os.path.join(work, name)):
            fail(f"missing {name}")
    tmp = tempfile.mkdtemp(prefix="bramble-fileio-")
    cpio = os.path.join(tmp, "fileio.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio,
                    f"apps/fileio.app={os.path.abspath(os.path.join(work, 'fileio.app'))}",
                    f"apps/fwatch.app={os.path.abspath(os.path.join(work, 'fwatch.app'))}"], check=True)
    if board == "pi3":
        try:
            results = pi3(tmp, cpio, initrd, qemu)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
        print("\nfileio: " + "; ".join(results))
        print("\nPASS: inotify, sendfile, splice, tee, vmsplice, fallocate, truncate, preadv2/pwritev2 and copy_file_range on the bfs store")
        return 0
    usb = []
    for port, (kind, fs, label) in enumerate(VOLUMES, start=3):
        path = os.path.join(tmp, f"{kind}.img")
        image(path, fs, label)
        usb += ["-drive", f"if=none,id={kind},format=raw,file={path}", "-device", f"usb-storage,drive={kind},id={kind},bus=usb-bus.0,port={port}"]
    sink = Sink()
    g = at.Guest(qemu + usb + ["-device", f"loader,file={cpio},addr={initrd},force-raw=on"])
    results = []
    try:
        if not g.wait(rb"bramble login: ", 180, 0):
            fail("no login prompt")
        for _, _, label in VOLUMES:
            if not g.wait(rf"on /Volumes/{label}\r?\n".encode(), 30, 0):
                fail(f"the {label} stick was not mounted")
        login(g)
        t = time.time()
        n = run_fileio(g, f"/tmp/fileio ram {sink.port}", "ram")
        results.append(f"ramfs: {n} checks in {time.time() - t:.0f} s")
        if not sink.got or sink.got[-1] != expected_source():
            fail(f"the host got {len(sink.got[-1]) if sink.got else 0} bytes from sendfile, not the 300 KiB source")
        results.append("sendfile sent 300 KiB to a host TCP server intact")
        for kind, _, label in VOLUMES:
            t = time.time()
            n = run_fileio(g, f"/Volumes/{label}/fileio {kind}", kind)
            results.append(f"{kind}: {n} checks in {time.time() - t:.0f} s")
        text, status = g.run("fwatch -t 1 /tmp", 30)
        if status != 2 or "Watches established." not in text:
            fail(f"fwatch -t 1 did not time out with 2: {status} {text!r}")
        text, status = g.run("fwatch /tmp/nowhere", 30)
        if status != 1 or "No such file or directory" not in text:
            fail(f"fwatch on a missing path: {status} {text!r}")
        results.append("fwatch timed out with 2 and reported a missing path")
        g.check("ls /Volumes/FIOFAT /Volumes/FIOEX", [], 0)
    finally:
        g.close()
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nfileio: " + "; ".join(results))
    print("\nPASS: inotify, sendfile, splice, tee, vmsplice, fallocate, truncate, preadv2/pwritev2 and copy_file_range on ramfs, FAT32 and exFAT")
    return 0


if __name__ == "__main__":
    sys.exit(main())
