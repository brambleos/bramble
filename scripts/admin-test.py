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

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
spec = importlib.util.spec_from_file_location("nettest", os.path.join(HERE, "net-test.py"))
net = importlib.util.module_from_spec(spec)
spec.loader.exec_module(net)

MB = 1 << 20


def exfat(path, size, label):
    sec, spc = 512, 8
    cs = sec * spc
    total = size // sec
    fat_off = 24
    count = (total - 64) // spc
    fat_len = ((count + 2) * 4 + sec - 1) // sec
    heap = (fat_off + fat_len + spc - 1) // spc * spc
    count = (total - heap) // spc
    upcase = b"".join(struct.pack("<H", c - 32 if 0x61 <= c <= 0x7A else c) for c in range(128))
    usum = 0
    for b in upcase:
        usum = ((usum >> 1) | (usum << 31)) & 0xFFFFFFFF
        usum = (usum + b) & 0xFFFFFFFF
    boot = bytearray(sec)
    boot[0:3] = b"\xEB\x76\x90"
    boot[3:11] = b"EXFAT   "
    struct.pack_into("<QQIIIIIIHHBBBB", boot, 64, 0, total, fat_off, fat_len, heap, count, 4, 0x1234ABCD, 0x0100, 0, 9, 3, 1, 0x80)
    boot[510:512] = b"\x55\xAA"
    ext = bytearray(sec)
    ext[510:512] = b"\x55\xAA"
    region = bytes(boot) + bytes(ext) * 8 + bytes(sec) * 2
    s = 0
    for i, b in enumerate(region):
        if i in (106, 107, 112):
            continue
        s = ((s >> 1) | (s << 31)) & 0xFFFFFFFF
        s = (s + b) & 0xFFFFFFFF
    region += struct.pack("<I", s) * (sec // 4)
    img = bytearray(size)
    img[0:len(region)] = region
    img[len(region):2 * len(region)] = region
    fat = struct.pack("<IIIII", 0xFFFFFFF8, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF)
    img[fat_off * sec:fat_off * sec + len(fat)] = fat
    cluster = lambda n: (heap + (n - 2) * spc) * sec
    img[cluster(2)] = 0b111
    img[cluster(3):cluster(3) + len(upcase)] = upcase
    units = label.encode("utf-16-le")
    root = bytearray(cs)
    root[0] = 0x83
    root[1] = len(label)
    root[2:2 + len(units)] = units
    root[32] = 0x81
    struct.pack_into("<IQ", root, 32 + 20, 2, (count + 7) // 8)
    root[64] = 0x82
    struct.pack_into("<I", root, 64 + 4, usum)
    struct.pack_into("<IQ", root, 64 + 20, 3, len(upcase))
    img[cluster(4):cluster(4) + cs] = root
    with open(path, "wb") as f:
        f.write(img)


# The drives hang on the machine's USB bus: the Pi's QEMU PCI USB set and the
# Dell's xHCI name it differently, and the Dell has no hub on the machine, so
# the two hub port-paths of the Pi take root ports there. One dict per table.
USB_BUS = os.environ.get("BRAMBLE_USB_BUS", "usb-bus.0")
USB_PORTS = {} if USB_BUS == "usb-bus.0" else {"3": "2", "1.2": "3", "1.3": "4"}
# Programs are built for the machine the test runs on (scripts/wyse-run.py
# passes the x86_64 triple; the Pi default keeps the old line).
ZIG_TARGET = os.environ.get("BRAMBLE_ZIG", "aarch64-linux-musl")


def usb(name, path, port):
    return ["-drive", f"if=none,id={name},format=raw,file={path}", "-device", f"usb-storage,drive={name},id={name},bus={USB_BUS},port={USB_PORTS.get(port, port)}"]


def boot(qemu, extra):
    g = net.Guest(qemu + extra)
    g.deadline = time.time() + net.TIMEOUT + 190 * net.SLOW
    g.login()
    return g


def main():
    fs_host, cpio, qemu = os.path.abspath(sys.argv[1]), sys.argv[2], sys.argv[3:]
    work = tempfile.mkdtemp(prefix="bramble-admin-")
    try:
        os.makedirs(os.path.join(work, "usr", "bin"))
        program = os.path.join(work, "usr", "bin", "cadmin")
        subprocess.run(["zig", "cc", "-target", ZIG_TARGET, "-fPIE", "-pie", "-O2", "-Wall", "-o", program, os.path.join(ROOT, "user", "linux", "cadmin", "main.c")], check=True)
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{os.path.join(work, 'usr')}"], check=True)
        fat, ex, bfs = (os.path.join(work, n) for n in ("fat.img", "exfat.img", "bfs.img"))
        with open(fat, "wb") as f:
            f.truncate(16 * MB)
        subprocess.run(["newfs_msdos", "-F", "16", "-S", "512", "-s", str(16 * MB // 512), "-v", "ADMFAT", fat], check=True, capture_output=True)
        exfat(ex, 8 * MB, "ADMEX")
        with open(bfs, "wb") as f:
            f.truncate(8 * MB)
        subprocess.run([fs_host, os.path.join(work, "fs"), "mkbfs", "--only", bfs, "--label", "ADMBFS"], check=True)
        disks = usb("fat", fat, "3") + usb("ex", ex, "1.2") + usb("bfs", bfs, "1.3")
        g = boot(qemu, disks)
        try:
            listed = g.run("lsblk", "NAME", "lsblk failed")
            names = re.findall(r"^(usb\d+-[\d.]+)\s", listed, re.M)
            # The three are found by the port each sits on, not by position:
            # on the Dell the boot stick is itself a USB disk and would join a
            # count or shift an order, and "all listed" means each of the three.
            want = [USB_PORTS.get(pt, pt) for pt in ("3", "1.2", "1.3")]
            found = {pt: [n for n in names if n.endswith("-" + pt)] for pt in want}
            if any(len(v) != 1 for v in found.values()):
                g.fail("the three disks are not all listed: " + " ".join(names))
            fat_dev, ex_dev, bfs_dev = (f"/dev/{found[pt][0]}" for pt in want)
            text = g.run("cadmin root; echo admin-done-$?", "admin-done-", "cadmin root did not finish", 60)
            if "admin root: all ok" not in text or "admin-done-0" not in text:
                g.fail("root checks: " + "; ".join(l for l in text.splitlines() if l.startswith("BAD")))
            text = g.run(
                f"cadmin disks vfat {fat_dev} /Volumes/ADMFAT /tmp/fat exfat {ex_dev} /Volumes/ADMEX /tmp/ex bfs {bfs_dev} - /tmp/bfs; echo admin-done-$?",
                "admin-done-",
                "cadmin disks did not finish",
                60,
            )
            if "admin disks: all ok" not in text or "admin-done-0" not in text:
                g.fail("disk checks: " + "; ".join(l for l in text.splitlines() if l.startswith("BAD")))
            text = g.run("hostname shellhost; hostname; uname -n; hostname bramble; echo names-done", "names-done", "hostname did not finish")
            if text.count("shellhost") < 3:
                g.fail("the hostname command did not set the host name")
            g.run("printf 'testerpass1\\ntesterpass1\\n' | adduser tester", "uid 1000", "adduser failed")
            text = g.run("sudo -u tester hostname evil; echo rc=$?", "rc=", "hostname as a user did not finish")
            if "rc=1" not in text:
                g.fail("a user could set the host name")
            text = g.run("sudo -u tester cadmin nonroot; echo admin-done-$?", "admin-done-", "cadmin nonroot did not finish", 60)
            if "admin nonroot: all ok" not in text or "admin-done-0" not in text:
                g.fail("user checks: " + "; ".join(l for l in text.splitlines() if l.startswith("BAD")))
            start = len(g.out)
            g.write("cadmin halt\r")
            if not g.pump("input test: done", 30, start):
                g.fail("reboot(RB_HALT_SYSTEM) did not shut down")
            g.proc.wait(timeout=20)
            g.pump(None, 1)
            tail = g.out[start:].decode(errors="replace")
            if "BAD" in tail or "Shutting down." not in tail:
                g.fail("halt checks: " + "; ".join(l for l in tail.splitlines() if l.startswith("BAD")))
            if g.proc.returncode != net.ISA_EXIT:
                g.fail(f"kernel exited with {g.proc.returncode}, expected {net.ISA_EXIT}")
            unknown = sorted(set(re.findall(r"unknown system call \d+", g.out.decode(errors="replace"))))
        finally:
            g.close()
        g = boot(qemu, [])
        try:
            start = len(g.out)
            g.write("cadmin restart\r")
            if not g.pump("input test: restarting", 30, start):
                g.fail("reboot(RB_AUTOBOOT) did not restart")
            if "Restarting." not in g.out[start:].decode(errors="replace"):
                g.fail("no restart message")
            g.proc.wait(timeout=20)
        finally:
            g.close()
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS: mount/umount2 (FAT, exFAT, bfs, tmpfs, bind, remount, detach, expire), chroot, sethostname/setdomainname, reboot, settimeofday/clock_settime/adjtimex, POSIX message queues, sched_*, getcpu, mlock*, personality, capget/capset, restart_syscall, root-only refusals")
    if unknown:
        print("kernel said: " + ", ".join(unknown))
    return 0


if __name__ == "__main__":
    sys.exit(main())
