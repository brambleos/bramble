#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)
at.TIMEOUT = 900

START = 2048
SECTORS = 522240
STICKS = [("fat", "MS-DOS FAT32", "STFAT"), ("exfat", "ExFAT", "STEX"), ("ext4", None, "STEXT")]
DIRS = ["/root"] + [f"/Volumes/{label}" for _, _, label in STICKS]
SBIN = ["/opt/homebrew/opt/e2fsprogs/sbin", "/usr/local/opt/e2fsprogs/sbin"]
SQLITE = "/Applications/sqlite3.app"
FLUSH = 15


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def mke2fs():
    found = shutil.which("mke2fs") or next((p for p in (os.path.join(d, "mke2fs") for d in SBIN) if os.path.exists(p)), None)
    if not found:
        fail("mke2fs not found; install e2fsprogs (brew install e2fsprogs)")
    return found


def ext4_image(path, label):
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(64 << 20)
    r = subprocess.run([mke2fs(), "-F", "-q", "-t", "ext4", "-L", label, part], capture_output=True, text=True)
    if r.returncode != 0:
        fail(f"mke2fs: {r.stderr or r.stdout}")
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x83, 0, 0, 0]) + struct.pack("<II", START, (64 << 20) // 512)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        with open(part, "rb") as p:
            f.write(p.read())
    os.remove(part)


def image(path, fs, label):
    if fs is None:
        return ext4_image(path, label)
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


def sd_card(path):
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(SECTORS * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(SECTORS), part], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        with open(part, "rb") as p:
            f.write(p.read())
        f.truncate(256 << 20)
    os.remove(part)


def boot(qemu, first):
    g = at.Guest(qemu)
    if first and not g.wait(rb"making bramble/system.bfs", 300, 0):
        g.close()
        fail("the card did not get a store")
    if not g.wait(rb"bramble login: ", 300, 0):
        g.close()
        fail("no login prompt")
    for _, _, label in STICKS:
        if not g.wait(rf"on /Volumes/{label}\r?\n".encode(), 60, 0):
            g.close()
            fail(f"the {label} stick was not mounted")
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(re.escape(at.PROMPT), 30, 0):
        g.close()
        fail("root could not log in over serial")
    return g


def cut(g, command, done, seconds=120, after=0):
    start = len(g.out)
    g.send(command + "\r")
    if not g.wait(re.escape(done.encode()), seconds, start):
        g.close()
        fail(f"'{command}' did not print {done!r}")
    if after:
        end = time.time() + after
        while time.time() < end:
            g.read(0.05)
    g.proc.kill()
    g.proc.wait()
    print(f"\n[power cut {after} s after '{done}']")


def ok(g, command, expect, seconds=300):
    text, status = g.run(command, seconds)
    if status != 0 or any(e not in text for e in expect) or "BAD" in text:
        g.close()
        fail(f"'{command}' ended with {status}: {text[-600:]!r}")
    return text


def main():
    work, sqlite, initrd, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    for path in (os.path.join(work, "cstore.app"), sqlite):
        if not os.path.isfile(path):
            fail(f"missing {path}")
    tmp = tempfile.mkdtemp(prefix="bramble-store-")
    results = []
    try:
        cpio = os.path.join(tmp, "store.cpio")
        subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio,
                        f"apps/cstore.app={os.path.abspath(os.path.join(work, 'cstore.app'))}",
                        f"apps/sqlite3.app={os.path.abspath(sqlite)}"], check=True)
        sd = os.path.join(tmp, "sd.img")
        sd_card(sd)
        drives = ["-drive", f"if=sd,format=raw,file={sd}", "-device", "usb-hub,bus=usb-bus.0,port=1"]
        for port, (kind, fs, label) in enumerate(STICKS, start=1):
            path = os.path.join(tmp, f"{kind}.img")
            image(path, fs, label)
            drives += ["-drive", f"if=none,id={kind},format=raw,file={path}", "-device", f"usb-storage,drive={kind},id={kind},bus=usb-bus.0,port=1.{port}"]
        qemu = qemu + drives + ["-device", f"loader,file={cpio},addr={initrd},force-raw=on"]

        g = boot(qemu, True)
        for d in ["/tmp"] + DIRS:
            ok(g, f"cstore unlinked {d}", ["all ok"])
            ok(g, f"cstore locks {d}", ["all ok"])
            ok(g, f"cstore wal {SQLITE} {d}/wal.db", ["all ok"])
        for d in DIRS[1:]:
            text = ok(g, f"ls -a {d}", [])
            if ".bramble-unlinked" in text or "cstore-" in text or "wal.db" in text:
                g.close()
                fail(f"{d} kept test files after the last close: {text!r}")
        results.append("unlinked open files kept their data until the last close on ramfs, bfs, FAT, exFAT and ext4, and gave the space back")
        results.append("POSIX and OFD record locks behaved on ramfs, bfs, FAT, exFAT and ext4")
        results.append("SQLite WAL with two processes on the default unix VFS on ramfs, bfs, FAT, exFAT and ext4")
        for d in DIRS:
            ok(g, f"echo gone > {d}/gone", [])
        cut(g, f"cstore churn {' '.join(DIRS)}; echo /root/s2 > /root/s2; mv /root/s2 /root/sd/s2; sync; echo synced $?", "synced 0")

        g = boot(qemu, False)
        ok(g, "cat /root/sd/s2", ["/root/s2"])
        for k, d in enumerate(DIRS):
            ok(g, f"cat {d}/sd/s", [f"line{k}"])
            ok(g, f"cstore same {d}/sd/big 300000 {k}", ["same"])
            text, status = g.run(f"ls {d}/gone")
            if status == 0:
                g.close()
                fail(f"{d}/gone was removed before sync but came back")
        results.append("files, a folder, a rename and a delete made just before sync survived a power cut right after it on the card store, FAT, exFAT and ext4")
        durable = [f"{d}/f{n}" for d in DIRS for n in (1, 2)]
        held = [f"+{d}/held" for d in DIRS]
        cut(g, "cstore durable 200000 20 " + " ".join(durable + held), "durable done")

        g = boot(qemu, False)
        for k, path in enumerate(durable):
            ok(g, f"cstore same {path} 200000 {23 + k}", ["same"])
        results.append("files written and fsynced or fdatasynced survived a power cut right after the call on the card store, FAT, exFAT and ext4")
        for d in DIRS:
            text = ok(g, f"ls -a {d}", [])
            if "held" in text or ".bramble-unlinked" in text:
                g.close()
                fail(f"a file unlinked while open at the power cut was left in {d}: {text!r}")
        results.append("files unlinked but still open at a power cut were gone after the reboot on every volume")
        mapped = [f"{d}/m" for d in DIRS]
        cut(g, "cstore map 524288 40 600 " + " ".join(mapped), "map done", after=FLUSH)

        g = boot(qemu, False)
        for k, path in enumerate(mapped):
            ok(g, f"cstore same {path} 524288 {44 + k}", ["same"])
        results.append(f"shared mappings written without msync reached the card store, FAT, exFAT and ext4 within {FLUSH} s and survived a power cut")
        g.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nstore: " + "; ".join(results))
    print("\nPASS: sync, fsync, fdatasync, background writeback, unlinked open files, record locks and SQLite WAL")
    return 0


if __name__ == "__main__":
    sys.exit(main())
