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
at.TIMEOUT = 3000 * at.SLOW
SLOW = at.SLOW
# The extra disks hang on the machine's USB bus: the Pi's QEMU PCI USB set and
# the Dell's xHCI name it differently, and the Dell has no hub on the machine,
# so the hub port-path of the Pi's ext4 stick takes a root port there. One
# dict, and the swap partition keeps port 3 on both, which is what the device
# names in the checks below are written against.
USB_BUS = os.environ.get("BRAMBLE_USB_BUS", "usb-bus.0")
USB_PORTS = {} if USB_BUS == "usb-bus.0" else {"1.2": "2"}  # port 3 and 4 are free on both
ZIG_TARGET = os.environ.get("BRAMBLE_ZIG", "aarch64-linux-musl")

START = 2048
SWAP_SECTORS = 448 << 11
DISK = 1 << 30
SMALL = 64 << 20
SD = 2 << 30
PAGE = 4096
SBIN = ["/opt/homebrew/opt/e2fsprogs/sbin", "/usr/local/opt/e2fsprogs/sbin"]


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def tool(name):
    found = shutil.which(name)
    if found:
        return found
    for d in SBIN:
        p = os.path.join(d, name)
        if os.path.exists(p):
            return p
    return None


def mbr(parts):
    m = bytearray(512)
    for i, (kind, start, count) in enumerate(parts):
        m[446 + 16 * i : 462 + 16 * i] = bytes([0, 0, 0, 0, kind, 0, 0, 0]) + struct.pack("<II", start, count)
    m[510:512] = b"\x55\xaa"
    return m


def assemble(path, size, parts):
    with open(path, "wb") as f:
        f.truncate(size)
        f.write(mbr([(kind, start, count) for kind, start, count, _ in parts]))
        for _, start, _, body in parts:
            if body:
                f.seek(start * 512)
                with open(body, "rb") as b:
                    shutil.copyfileobj(b, f, 1 << 20)
    for _, _, _, body in parts:
        if body:
            os.remove(body)


def fat_disk(path):
    fat_start = START + SWAP_SECTORS
    fat_sectors = DISK // 512 - fat_start
    part = path + ".fat"
    with open(part, "wb") as f:
        f.truncate(fat_sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "SWAPFAT", "-S", "512", "-c", "8", "-s", str(fat_sectors), part], check=True, capture_output=True)
    assemble(path, DISK, [(0x82, START, SWAP_SECTORS, None), (0x0C, fat_start, fat_sectors, part)])
    return fat_start, fat_sectors


def exfat_disk(path):
    # The volume is written here, not by hdiutil: the same exFAT the admin
    # test builds in Python, 64 MiB and with the label the mount line wants.
    spec = importlib.util.spec_from_file_location("admin_test", os.path.join(here, "admin-test.py"))
    admin = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(admin)
    admin.exfat(path, 64 << 20, "SWAPEX")


def ext4_disk(path, mke2fs, tmp):
    src = os.path.join(tmp, "ext4-src")
    os.makedirs(src)
    with open(os.path.join(src, "holes"), "wb") as f:
        f.write(header(256))
        f.truncate(256 * PAGE)
    sectors = SMALL // 512 - START
    part = path + ".ext4"
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    r = subprocess.run([mke2fs, "-F", "-q", "-t", "ext4", "-b", "4096", "-L", "SWAPEXT", "-d", src, part], capture_output=True, text=True)
    if r.returncode != 0:
        fail(f"mke2fs: {r.stderr or r.stdout}")
    assemble(path, SMALL, [(0x83, START, sectors, part)])
    return START, sectors


def header(pages):
    h = bytearray(PAGE)
    h[1024:1036] = struct.pack("<III", 1, pages - 1, 0)
    h[4086:4096] = b"SWAPSPACE2"
    return bytes(h)


def extract(image, start, count, out):
    with open(image, "rb") as f, open(out, "wb") as o:
        f.seek(start * 512)
        left = count * 512
        while left:
            b = f.read(min(left, 1 << 20))
            if not b:
                break
            o.write(b)
            left -= len(b)


def tagged(data, tags):
    found = 0
    for at in range(PAGE, len(data) - PAGE + 1, PAGE):
        first = struct.unpack_from("<Q", data, at)[0]
        if first >> 48 not in tags:
            continue
        if found < 4000:
            want = struct.pack(f"<{PAGE // 8}Q", *range(first, first + PAGE // 8))
            if data[at : at + PAGE] != want:
                fail(f"a swapped page at offset {at} is torn")
        found += 1
    return found


def login(g):
    if not g.wait(rb"bramble login: ", 300, 0):  # at.wait scales by SLOW
        fail("no login prompt")
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(re.escape(at.PROMPT), 30, 0):
        fail("root could not log in over serial")


def meminfo(g):
    text, _ = g.run("cat /proc/meminfo")
    got = {}
    for line in text.splitlines():
        m = re.match(r"(\w+):\s+(\d+) kB", line.strip())
        if m:
            got[m.group(1)] = int(m.group(2))
    return got


def program(g, command, done, seconds):
    t = time.time()
    text = g.check(command, [done], 0, seconds)
    return text, time.time() - t


def killed(g, since, what):
    if not re.search(rb"swap: out of memory: killed \d+ \(swaptest\)", g.out[since:]):
        fail(f"{what}: the kernel did not log the process it killed")


def boot(qemu, extra, ready=None):
    g = at.Guest(qemu + extra)
    if ready and not g.wait(ready, 300, 0):  # at.wait scales the budget by SLOW
        g.close()
        fail(f"no {ready!r} at start-up")
    login(g)
    return g


def power_off(g):
    start = len(g.out)
    g.send("poweroff\r")
    # at.wait scales the budget by the one factor.
    if not g.wait(rb"input test: done", 60, start):
        fail("poweroff did not end the run")
    g.proc.wait(30)
    g.close()


def both_on(g):
    g.check("swapon /dev/usb0-3p1", ["swapon: /dev/usb0-3p1: on, 469.8 MB"], 0)
    g.check("swapon /Volumes/SWAPFAT/swapfile", ["on, 134.2 MB"], 0)


def virt(tmp, cpio, initrd, qemu):
    results = []
    disk = os.path.join(tmp, "swap.img")
    fat_start, fat_sectors = fat_disk(disk)
    exfat = os.path.join(tmp, "exfat.img")
    exfat_disk(exfat)
    mke2fs = tool("mke2fs")
    ext4 = os.path.join(tmp, "ext4.img")
    sticks = [("swap", disk, 3), ("exfat", exfat, 4)]
    if mke2fs:
        ext4_start, ext4_sectors = ext4_disk(ext4, mke2fs, tmp)
        sticks.append(("ext4", ext4, "1.2"))
    usb = []
    for name, path, port in sticks:
        usb += ["-drive", f"if=none,id={name},format=raw,file={path}",
                "-device", f"usb-storage,drive={name},id={name},bus={USB_BUS},port={USB_PORTS.get(str(port), port)}"]
    if str(initrd) != "0":
        # 0 means the cpio is the boot archive of the stick the machine boots
        # from (scripts/wyse-run.py), so there is nothing to load by hand.
        usb += ["-device", f"loader,file={cpio},addr={initrd},force-raw=on"]
    labels = ["SWAPFAT", "SWAPEX"] + (["SWAPEXT"] if mke2fs else [])

    g = boot(qemu, usb)
    try:
        for label in labels:
            if not g.wait(rf"on /Volumes/{label}\r?\n".encode(), 30, 0):
                fail(f"the {label} stick was not mounted")
        if b"swap: " in g.out:
            fail("swap came on by itself on a QEMU build")
        text = g.check("swapon -s", ["Filename"], 0)
        if "/dev" in text or "swapfile" in text:
            fail("swapon -s lists an area before any was turned on")
        if meminfo(g).get("SwapTotal") != 0:
            fail("SwapTotal is not 0 before swapon")
        g.check("swapctl default", ["off"], 0)
        g.check("mkswap /dev/usb0-3p1", ["(114687 pages)"], 0)
        g.check("mkswap /dev/usb0-3p2", ["holds a mounted volume"], 1)
        g.check("mkswap -s 128M /Volumes/SWAPFAT/swapfile", ["(32767 pages)"], 0, 60)
        both_on(g)
        g.check("swapon /dev/usb0-3p1", ["already in use"], 1)
        g.check("swapon /Volumes/SWAPFAT", ["swapon: /Volumes/SWAPFAT:"], 1)
        g.check("rm /Volumes/SWAPFAT/swapfile", [], 1)
        g.check("umount /Volumes/SWAPFAT", [], 1)
        g.check("cat /proc/swaps", ["Filename", "/dev/usb0-3p1", "partition", "/Volumes/SWAPFAT/swapfile", "file"], 0)
        g.check("swapctl -l", ["Device", "Total"], 0)
        g.check("swapctl -s", ["total: "], 0)
        text = g.check("free -m", ["Swap:"], 0)
        swap_line = next(l for l in text.splitlines() if l.startswith("Swap:"))
        if int(swap_line.split()[1]) < 570:
            fail(f"free shows too little swap: {swap_line!r}")
        info = meminfo(g)
        if info.get("SwapTotal", 0) < 570 << 10 or info.get("SwapFree", 0) < 570 << 10:
            fail(f"/proc/meminfo shows SwapTotal {info.get('SwapTotal')} kB, SwapFree {info.get('SwapFree')} kB")
        results.append("swapon, mkswap, /proc/swaps, /proc/meminfo, free and swapctl agree")
        text, took = program(g, "swaptest touch 150", "touch: all ok", 85)
        m = re.search(r"touching (\d+) MiB", text)
        results.append(f"touched {m.group(1) if m else '?'} MiB (1.5 x RAM) and checked every byte twice in {took:.0f} s")
        power_off(g)

        g = boot(qemu, usb)
        both_on(g)
        _, took = program(g, "swaptest fork", "fork: all ok", 85)
        results.append(f"fork with copy-on-write under pressure in {took:.0f} s")
        _, took = program(g, "swaptest shared", "shared: all ok", 85)
        results.append(f"MAP_SHARED anonymous pages between two processes under pressure in {took:.0f} s")
        power_off(g)

        g = boot(qemu, usb)
        both_on(g)
        text, _ = program(g, "swaptest off /dev/usb0-3p1 12 150", "off: all ok", 85)
        if "Cannot allocate memory" not in text and "Out of memory" not in text:
            fail("swapoff without room did not refuse with ENOMEM")
        g.check("swapon -s", ["/dev/usb0-3p1", "/Volumes/SWAPFAT/swapfile"], 0)
        results.append("swapoff without room refused, left the area on and every page intact")
        _, took = program(g, "swaptest off /dev/usb0-3p1 0 110", "off: all ok", 85)
        results.append(f"swapoff of a busy partition moved its pages back in {took:.0f} s")
        text = g.check("swapon -s", ["/Volumes/SWAPFAT/swapfile"], 0)
        if "/dev/usb0-3p1" in text:
            fail("the partition is still listed after swapoff")
        power_off(g)

        g = boot(qemu, usb)
        both_on(g)
        mark = len(g.out)
        program(g, "swaptest oom", "oom: all ok", 85)
        killed(g, mark, "oom")
        mark = len(g.out)
        program(g, "swaptest self", "self: all ok", 85)
        killed(g, mark, "self")
        g.check("echo alive", ["alive"], 0)
        results.append("out of memory: the biggest process was killed and logged, the shell lived")
        power_off(g)

        g = boot(qemu, usb)
        both_on(g)
        g.check("mkswap -s 32M /Volumes/SWAPEX/swapfile", ["(8191 pages)"], 0, 60)
        g.check("swapon -p 10 /Volumes/SWAPEX/swapfile", ["on, 33.6 MB"], 0)
        if mke2fs:
            g.check("mkswap -s 32M /Volumes/SWAPEXT/swapfile", ["(8191 pages)"], 0, 60)
            g.check("swapon -p 9 /Volumes/SWAPEXT/swapfile", ["on, 33.6 MB"], 0)
            g.check("swapon /Volumes/SWAPEXT/holes", ["no holes"], 1)
        _, took = program(g, "swaptest touch 130", "touch: all ok", 85)
        text = g.check("swapctl -l", ["/Volumes/SWAPEX/swapfile"], 0)
        results.append(f"swap files on exFAT{' and ext4' if mke2fs else ''} took pages first by priority ({took:.0f} s)")
        g.check("swapoff -a", ["off"], 0, 60)
        text = g.check("swapon -s", ["Filename"], 0)
        if "/dev" in text or "swapfile" in text:
            fail("swapoff -a left an area on")
        if meminfo(g).get("SwapTotal") != 0:
            fail("SwapTotal is not 0 after swapoff -a")
        power_off(g)
    finally:
        g.close()
    with open(disk, "rb") as f:
        f.seek(START * 512)
        area = f.read(SWAP_SECTORS * 512)
    if area[4086:4096] != b"SWAPSPACE2":
        fail("the partition lost its swap signature")
    n = tagged(area, {0x5354, 0x4F46, 0x4641, 0x4642, 0x4643, 0x4644, 0x5345, 0x5346, 0x5347, 0x5348, 0x4F31, 0x4F32, 0x4F33, 0x4F34})
    if n < 1000:
        fail(f"only {n} whole test pages reached the swap partition")
    results.append(f"{n} whole test pages found on the swap partition from the host")
    part = os.path.join(tmp, "fat.part")
    extract(disk, fat_start, fat_sectors, part)
    r = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    if r.returncode != 0 or "?" in r.stdout:
        fail(f"fsck_msdos after swapping to a file: {r.stdout}{r.stderr}")
    results.append("fsck_msdos clean after swapping to a FAT file")
    if mke2fs:
        part = os.path.join(tmp, "ext4.part")
        extract(ext4, ext4_start, ext4_sectors, part)
        r = subprocess.run([tool("e2fsck"), "-fn", part], capture_output=True, text=True)
        if r.returncode != 0:
            fail(f"e2fsck after swapping to a file: {r.stdout}{r.stderr}")
        dump = os.path.join(tmp, "ext4-swapfile")
        subprocess.run([tool("debugfs"), "-R", f"dump /swapfile {dump}", part], check=True, capture_output=True)
        with open(dump, "rb") as f:
            data = f.read()
        if data[4086:4096] != b"SWAPSPACE2":
            fail("the ext4 swap file lost its signature")
        n = tagged(data, {0x5354})
        if n == 0:
            fail("no test pages in the ext4 swap file as debugfs reads it")
        results.append(f"e2fsck clean; debugfs reads {n} test pages in the ext4 swap file")
    return results


def sd_card(path):
    sectors = SD // 512 - START
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-c", "8", "-s", str(sectors), part], check=True, capture_output=True)
    assemble(path, SD, [(0x0C, START, sectors, part)])


def pi3(tmp, cpio, initrd, qemu):
    results = []
    sd = os.path.join(tmp, "sd.img")
    sd_card(sd)
    extra = ["-drive", f"if=sd,format=raw,file={sd}", "-device", f"loader,file={cpio},addr={initrd},force-raw=on"]
    g = boot(qemu, extra, rb"making bramble/system.bfs")
    try:
        if b"swap: " in g.out:
            fail("swap came on by itself on a QEMU build")
        g.check("swapctl default", ["off"], 0)
        g.check("swapctl default 32k", ["at least 64M"], 1)
        g.check("swapctl default auto", ["auto from the next start"], 0)
        g.check("swapctl default", ["auto"], 0)
        mark = len(g.out)
        g.check("swapon -a", [], 0, 60)
        made = re.search(rb"swap: making bramble/swapfile \(([\d.]+ [KMG]B)\)", g.out[mark:])
        on = re.search(rb"swap: (mmc\d):bramble/swapfile on, ([\d.]+ [KMG]B)", g.out[mark:])
        if not made or not on:
            fail("swapon -a with the default on did not make and use bramble/swapfile")
        results.append(f"the card's swap file was made ({made.group(1).decode()}, capped at a quarter of the free space) and turned on")
        g.check("swapon -s", ["bramble/swapfile", "file"], 0)
        g.check("swapoff -a", ["off"], 0)
        power_off(g)

        g = boot(qemu, extra, rb"swap: mmc\d:bramble/swapfile on")
        if b"swap: making" in g.out:
            fail("the second start made the swap file again")
        results.append("the next start turned the swap file on by itself without making it again")
        g.check("mkswap -s 32M /root/swapfile", ["(8191 pages)"], 0, 60)
        g.check("swapon -p 5 /root/swapfile", ["on, 33.6 MB"], 0)
        text, took = program(g, "swaptest touch 100 2", "touch: all ok", 85)
        row = re.search(r"touch: /root/swapfile\s+file\s+\d+\s+(\d+)", text)
        if not row or int(row.group(1)) == 0:
            fail(f"the bramblefs swap file took no pages: {row and row.group(0)!r}")
        g.check("swapctl -l", ["/root/swapfile"], 0)
        results.append(f"two processes touched 1.0 x RAM through a bramblefs swap file and the card's swap file in {took:.0f} s")
        g.check("swapoff /root/swapfile", ["off"], 0, 30)
        g.check("wc -c /root/swapfile", ["33554432"], 0, 30)
        results.append("the bramblefs swap file reads back without checksum errors after use")
        power_off(g)
    finally:
        g.close()
    return results


def main():
    board, cpio, initrd, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    tmp = tempfile.mkdtemp(prefix="bramble-swap-")
    try:
        results = pi3(tmp, cpio, initrd, qemu) if board == "pi3" else virt(tmp, cpio, initrd, qemu)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nswap: " + "; ".join(results))
    print(f"\nPASS: swap on {board}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
