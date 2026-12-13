#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)
at.TIMEOUT = 1200
spec = importlib.util.spec_from_file_location("fileio_test", os.path.join(here, "fileio-test.py"))
fio = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fio)

DIR = "/root/pc"
BIG = 24 << 20


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def pat(seed, off, n):
    return bytes(((i * 131 + seed * 29 + (i >> 12) * 7) & 0xFF) for i in range(off, off + n))


def fnv(data):
    h = 0xCBF29CE484222325
    for b in data:
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


class Model:
    def __init__(self):
        self.data = bytearray()

    def fill(self, seed, n):
        self.data = bytearray(pat(seed, 0, n))

    def put(self, seed, off, n):
        if len(self.data) < off + n:
            self.data.extend(bytes(off + n - len(self.data)))
        self.data[off : off + n] = pat(seed, off, n)

    def trunc(self, n):
        self.data = self.data[:n] + bytearray(max(0, n - len(self.data)))


def summed(g, path, model, step):
    text, status = g.run(f"pcachetest sum {path}", 120)
    m = re.search(r"sum size (\d+) mmap (\w+) private (\w+) pread (\w+) read (\w+)", text)
    if status != 0 or not m:
        fail(f"{step}: pcachetest sum ended with {status}: {text[-300:]!r}")
    want = fnv(model.data)
    size = int(m.group(1))
    if size != len(model.data):
        fail(f"{step}: the file has {size} bytes, not {len(model.data)}")
    for name, got in zip(("mmap", "private", "pread", "read"), m.groups()[1:]):
        if got != want:
            fail(f"{step}: {name} saw different bytes ({got}, not {want})")
    print(f"\n== ok {step}: {size} bytes the same by mmap, private mmap, pread and read", flush=True)


def same(g, path, want, step):
    text, status = g.run(f"pcachetest sum {path}", 120)
    m = re.search(r"sum size (\d+) mmap (\w+) private (\w+) pread (\w+) read (\w+)", text)
    if status != 0 or not m:
        fail(f"{step}: pcachetest sum ended with {status}: {text[-300:]!r}")
    if int(m.group(1)) != want[0]:
        fail(f"{step}: the file has {m.group(1)} bytes, not {want[0]}")
    for name, got in zip(("mmap", "private", "pread", "read"), m.groups()[1:]):
        if got != want[1]:
            fail(f"{step}: {name} saw different bytes ({got}, not {want[1]})")
    print(f"\n== ok {step}: {want[0]} bytes the same by mmap, private mmap, pread and read", flush=True)


DB = r"db (\d+) pwrites, (\d+) us each, (\d+) syncs, (\d+) us each, hash (\w+) size (\d+)"


def ran(g, command, step):
    text, status = g.run(command, 300)
    if status != 0 or "BAD" in text:
        fail(f"{step}: '{command}' ended with {status}: {text[-400:]!r}")
    return text


def timed(g, path, step, chunk=65536):
    text = ran(g, f"pcachetest time {path} {chunk}", step)
    m = re.search(r"timed (\d+) bytes in (\d+) us hash (\w+)", text)
    if not m or int(m.group(1)) != BIG:
        fail(f"{step}: {text[-300:]!r}")
    return int(m.group(2)), m.group(3)


def main():
    work, initrd, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    app = os.path.abspath(os.path.join(work, "pcachetest.app"))
    if not os.path.isfile(app):
        fail(f"missing {app}")
    tmp = tempfile.mkdtemp(prefix="bramble-pcache-")
    cpio = os.path.join(tmp, "pcache.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"apps/pcachetest.app={app}"], check=True)
    sd = os.path.join(tmp, "sd.img")
    fio.sd_card(sd, 3 * fio.SECTORS)
    machine = " ".join(qemu)
    if "raspi4b" in machine:
        card = ["-drive", f"if=none,id=card,format=raw,file={sd}", "-device", "sd-card,drive=card,bus=/generic-sdhci/sd-bus"]
    elif "virt" in machine:
        card = ["-device", "sdhci-pci,sd-spec-version=3", "-drive", f"if=none,id=card,format=raw,file={sd}", "-device", "sd-card,drive=card"]
    else:
        card = ["-drive", f"if=sd,format=raw,file={sd}"]
    boot = qemu + card + ["-device", f"loader,file={cpio},addr={initrd},force-raw=on"]
    g = at.Guest(boot)
    results = []
    try:
        if not g.wait(rb"making bramble/system.bfs", 300, 0):
            fail("the card did not get a store")
        fio.login(g)
        g.check("df /root", ["mmc0"], 0)
        ran(g, f"mkdir -p {DIR}", "mkdir")
        text = ran(g, f"pcachetest live {DIR}/live", "live")
        if "pcache live: all ok" not in text:
            fail(f"live: {text[-400:]!r}")
        results.append(f"{text.count('ok ')} checks while mapped")
        f = f"{DIR}/f"
        m = Model()
        ran(g, f"pcachetest fill {f} 1 70000", "fill")
        m.fill(1, 70000)
        summed(g, f, m, "written")
        summed(g, f, m, "read again from the cache")
        ran(g, f"pcachetest put {f} 2 5000 9000", "put")
        m.put(2, 5000, 9000)
        summed(g, f, m, "pwrite into a cached file")
        ran(g, f"pcachetest mapput {f} 3 20000 5000", "mapput")
        m.put(3, 20000, 5000)
        summed(g, f, m, "stores through a mapping that is gone")
        ran(g, "sync", "sync")
        summed(g, f, m, "after sync")
        ran(g, f"pcachetest trunc {f} 10000", "trunc down")
        m.trunc(10000)
        summed(g, f, m, "truncated")
        ran(g, f"pcachetest trunc {f} 30000", "trunc up")
        m.trunc(30000)
        summed(g, f, m, "grown")
        ran(g, f"pcachetest put {f} 6 29000 4000", "put past the end")
        m.put(6, 29000, 4000)
        summed(g, f, m, "written past the end")
        ran(g, f"pcachetest put {f} 8 1234 300000", "big pwrite")
        m.put(8, 1234, 300000)
        summed(g, f, m, "a 300 KB pwrite over and past the end")
        ran(g, f"pcachetest put {f} 9 70001 200000", "big pwrite inside")
        m.put(9, 70001, 200000)
        summed(g, f, m, "a 200 KB pwrite inside the file")
        ran(g, f"pcachetest put {f} 10 400000 131072", "big pwrite after a gap")
        m.put(10, 400000, 131072)
        summed(g, f, m, "a 128 KB pwrite after a gap")
        ran(g, "sync", "sync after big writes")
        summed(g, f, m, "big writes after sync")
        ran(g, f"pcachetest swap {f} 4 50000", "rename over")
        m.fill(4, 50000)
        summed(g, f, m, "renamed over")
        ran(g, f"rm {f}", "rm")
        ran(g, f"pcachetest fill {f} 5 33333", "fill after rm")
        m.fill(5, 33333)
        summed(g, f, m, "removed and made again")
        ran(g, f"pcachetest fill {f} 7 1000", "rewrite shorter")
        m.fill(7, 1000)
        summed(g, f, m, "rewritten shorter")
        ran(g, f"cp {f} {f}.copy", "cp")
        summed(g, f"{f}.copy", m, "copied")
        ran(g, f"mv {f}.copy {f}", "mv over")
        summed(g, f, m, "moved over itself")
        results.append("write, pwrite, stores through a mapping, truncate, rename over, rm and cp seen by the next program")
        db = f"{DIR}/db"
        text = ran(g, f"pcachetest db {db} 13 256 3000 0", "db")
        hit = re.search(DB, text)
        if not hit or "db: all ok" not in text:
            fail(f"db: {text[-400:]!r}")
        dbsum = (int(hit.group(6)), hit.group(5))
        same(g, db, dbsum, "db read by the next program")
        results.append(f"3000 small pwrites checked by pread and fstat: {hit.group(2)} us per pwrite, {hit.group(4)} us per fdatasync")
        text = ran(g, f"pcachetest ghost {DIR}/ghost", "ghost")
        if "ghost: all ok" not in text:
            fail(f"ghost: {text[-400:]!r}")
        text = ran(g, f"pcachetest append {DIR}/append 3000", "append")
        hit = re.search(r"append (\d+ writes.*)", text)
        if not hit or "append: all ok" not in text:
            fail(f"append: {text[-600:]!r}")
        results.append("appends checked by fstat, SEEK_END, stat after close and read back, then O_DSYNC, RWF_DSYNC, sync_file_range, sync and syncfs: " + hit.group(1).strip())
        before = ran(g, "cat /proc/bramble/speed", "speed")
        text = ran(g, f"pcachetest txn {DIR} 100", "txn")
        after = ran(g, "cat /proc/bramble/speed", "speed")
        hit = re.search(r"txn (\d+: .*)", text)
        if not hit or "txn: all ok" not in text:
            fail(f"txn: {text[-600:]!r}")
        results.append("journal, data, clean and threaded fsyncs and small replaces by rename: " + hit.group(1).strip())
        print("fsync before: " + "".join(x.strip() for x in before.splitlines() if x.startswith("fsync_parts")))
        print("fsync after: " + "".join(x.strip() for x in after.splitlines() if x.startswith("fsync_parts")))
        print("calls after: " + " ".join(x.strip() for x in after.splitlines() if x.startswith(("call 82 ", "call 64 ", "call 38 ", "call 68 "))))
        for tag, text in (("before", before), ("after", after)):
            print(f"core0 {tag}: " + " | ".join(x.strip() for x in text.splitlines() if x.startswith(("core0_loop_ms", "calls ", "write_parts", "write_kinds", "poll_parts", "fsync_parts", "device_us", "device_share", "queue_parks", "file_writes"))))
        text = ran(g, f"pcachetest names {DIR}/names 200", "names")
        hit = re.search(r"names (stat .*)", text)
        if not hit or "names: all ok" not in text:
            fail(f"names: {text[-600:]!r}")
        results.append("names checked after mkdir, rmdir, create, write, ftruncate, fchmod, rename and unlink, per call: " + hit.group(1).strip())
        held = f"{DIR}/held"
        start = len(g.out)
        g.send(f"pcachetest db {held} 17 128 1500 900\r")
        if not g.wait(rb"db holding", 600, start):
            fail("the held db did not finish writing")
        hit = re.search(DB, g.out[start:].decode(errors="replace"))
        if not hit:
            fail("the held db printed no hash")
        heldsum = (int(hit.group(6)), hit.group(5))
        g.wait(rb"(?!)", 20, len(g.out))
        g.close()
        g = at.Guest(boot)
        fio.login(g)
        same(g, held, heldsum, "written by a program still running when the power was cut 20 s later")
        same(g, db, dbsum, "db after the power cut")
        summed(g, f, m, "after the power cut")
        results.append("a file still open with buffered writes and a closed one both came back after a power cut")
        big = f"{DIR}/big"
        ran(g, f"pcachetest fill {big} 9 {BIG}", "fill big")
        want = fnv(pat(9, 0, BIG))
        times = []
        for k in range(3):
            us, h = timed(g, big, f"big read {k + 1}")
            if h != want:
                fail(f"big read {k + 1}: hash {h}, not {want}")
            times.append(us)
        results.append("reading 24 MiB three times: " + ", ".join(f"{t / 1000:.0f} ms" for t in times))
        small = f"{DIR}/small"
        ran(g, f"pcachetest fill {small} 11 {BIG}", "fill small")
        want = fnv(pat(11, 0, BIG))
        times = []
        for k in range(2):
            us, h = timed(g, small, f"4 KiB read {k + 1}", 4096)
            if h != want:
                fail(f"4 KiB read {k + 1}: hash {h}, not {want}")
            times.append(us)
        results.append("reading 24 MiB 4 KiB at a time twice: " + ", ".join(f"{t / 1000:.0f} ms" for t in times))
        ran(g, f"rm -r {DIR}", "clean up")
        text = ran(g, "cat /proc/bramble/speed", "speed")
        results.append("since the power cut: " + "; ".join(x.strip() for x in text.splitlines() if x.startswith(("file_async", "file_writes"))))
    finally:
        g.close()
        shutil.rmtree(tmp, ignore_errors=True)
    print("\npcache: " + "; ".join(results))
    print("\nPASS: file pages stay right across write, truncate, rename, unlink and mappings, on the bfs store")
    return 0


if __name__ == "__main__":
    sys.exit(main())
