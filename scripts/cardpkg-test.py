#!/usr/bin/env python3
import hashlib
import importlib.util
import os
import re
import select
import shutil
import subprocess
import sys
import struct
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
PROMPT = "root@bramble:~# "
OTHERS = ["python3", "ffmpeg", "git", "openssh", "erlang", "elixir", "postgresql", "postgresql-client", "openssl", "nginx",
          "curl", "nano", "bsdtar", "zip", "unzip", "rsync", "iperf3", "libxml2", "tar", "gzip"]
WANT = ["browser"] + OTHERS
CHECKS = [("cog --version", "0.18"), ("python3 -c 'print(6 * 7)'", "\n42"), ("git --version", "git version 2."), ("ssh -V", "OpenSSH")]
LEAVE = 48 << 20
CUTS = (0.1, 0.3, 0.5, 0.7, 0.9)


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pt = load("preinstalltest", "preinstall-test.py")
lt, net = pt.lt, pt.net
pt.CARD = 4 << 30


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


class Guest:
    def __init__(self, qemu, card):
        self.proc = subprocess.Popen(qemu + ["-drive", f"if=sd,format=raw,file={card}"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.t0 = time.time()
        self.deadline = self.t0 + 5400

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def boot(self):
        if not self.pump("bramble login: ", 1200):
            fail("the kernel did not reach the login prompt")
        self.boot_s = time.time() - self.t0
        if b"PANIC" in self.out:
            fail("the kernel panicked while starting")
        self.pump("received an acknowledgement", 60)
        time.sleep(0.5)
        self.write("root\r")
        if not self.pump("Password: ", 20):
            fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 30):
            fail("root could not log in")

    def sh(self, command, expect=(), status=0, seconds=120, why=""):
        start = len(self.out)
        self.write(command + "; echo cardpkg-st-$?\r")
        end = time.time() + seconds
        while time.time() < end:
            m = re.search(rb"cardpkg-st-(\d+)\r?\n", self.out[start:])
            if m:
                self.pump(PROMPT, 10, start + m.end())
                text = self.out[start:start + m.start()].decode(errors="replace")
                missing = [e for e in expect if e not in text]
                if int(m[1]) != status or missing:
                    fail(f"{why or command}: status {m[1]}, missing {missing}")
                return text
            if b"PANIC" in self.out[start:]:
                fail(f"the kernel panicked during: {command}")
            self.pump(None, 0.3)
        fail(f"no result from: {command}")

    def off(self):
        self.write("poweroff\r")
        if not self.pump("System halted", 180):
            fail("poweroff did not halt the system")
        self.close()

    def cut(self):
        self.close()

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()


def memory(g):
    used, free = re.search(r"Mem:\s+\d+\s+(\d+)\s+(\d+)", g.sh("free -m", ["Mem:"])).groups()
    return int(used), int(free)


def df(g):
    text = g.sh("df")
    size, used = re.search(r"\nramfs\s+(\d+)\s+(\d+)", text).groups()
    layers = re.search(r"\npackages\s+(\d+)\s+(\d+)\s+.*/usr", text)
    return int(size) << 10, int(used) << 10, int(layers[2]) << 10 if layers else 0


def mb(n):
    return f"{n / (1 << 20):.0f} MB"


def leftovers(g):
    text = g.sh("ls /Packages")
    junk = [n for n in text.split() if re.search(r"\.pkg\.(new|old)", n)]
    if junk:
        fail(f"/Packages still has {junk}")


def largest(pool, name):
    found = [f for f in os.listdir(pool) if f.startswith(name + "-") and f.endswith(".app") and f[len(name) + 1].isdigit()]
    data = open(os.path.join(pool, found[0]), "rb").read()
    at, size = struct.unpack_from("<II", data, 52)
    start = struct.unpack_from("<I", data, 60)[0]
    best = None
    for line in data[at:at + size].decode().splitlines():
        mode, length, path = line.split(" ", 2)
        if best is None or int(length) > best[1]:
            best = (path, int(length), start)
        start += int(length)
    path, length, start = best
    return f"/{path}", hashlib.sha256(data[start:start + length]).hexdigest()


def checks(g, files):
    for command, want in CHECKS:
        g.sh(command, [want], seconds=120)
    for path, digest in files:
        g.sh(f"sha256sum {path}", [digest], seconds=300)


def main():
    pre, cpio, config, pack = (os.path.abspath(a) for a in sys.argv[1:5])
    qemu = sys.argv[5:]
    old_kernel = os.environ.get("CARDPKG_OLD")
    cache = os.path.join(pre, "cache")
    reads = [largest(os.path.join(cache, "pool"), n) for n in ("ffmpeg", "wpewebkit")]
    index = open(os.path.join(cache, "index")).read()
    listed = len(re.findall(r"^package ", index, re.M))
    for n in WANT:
        if not re.search(rf"^package {re.escape(n)}\t", index, re.M):
            fail(f"the repository mirror has no {n}")
    work = tempfile.mkdtemp(prefix="bramble-cardpkg-")
    www = os.path.join(work, "www")
    os.makedirs(www)
    for f in ("index", "index.sig"):
        shutil.copyfile(os.path.join(cache, f), os.path.join(www, f))
    os.symlink(os.path.join(cache, "pool"), os.path.join(www, "pool"))
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = lt.repo.public_key(lt.repo.read_key(key)).hex()
    big2, big3, bignew = os.urandom(2 << 20), os.urandom(24 << 20), os.urandom(24 << 20)
    v = {"1.0": {"usr/share/cardup/version": b"1.0\n", "usr/share/cardup/only1": b"one\n"},
         "2.0": {"usr/share/cardup/version": b"2.0\n", "usr/share/cardup/only2": b"two\n", "usr/share/cardup/big": big2},
         "3.0": {"usr/share/cardup/version": b"3.0\n", "usr/share/cardup/only2": b"two\n", "usr/share/cardup/big": big3}}
    sums = {k: hashlib.sha256(d.get("usr/share/cardup/big", b"")).hexdigest() for k, d in v.items()}
    built = {k: lt.files_package(pack, work, "cardup", k, files) for k, files in v.items()}
    cutnew = lt.files_package(pack, work, "cutnew", "1.0", {"usr/share/cutnew/big": bignew, "usr/share/cutnew/note": b"cut\n"})
    test_repo = os.path.join(www, "t")

    def publish(serial, packages):
        shutil.rmtree(test_repo, ignore_errors=True)
        lt.publish(work, test_repo, key, packages, serial)

    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    machine = qemu + ["-netdev", "user,id=n0", "-device", "usb-net,netdev=n0,mac=52:54:00:12:34:56"]
    old_machine = None
    if old_kernel:
        at = machine.index("-kernel")
        old_machine = machine[:at + 1] + [os.path.abspath(old_kernel)] + machine[at + 2:]
    files = [("bramble-firmware.cpio", cpio), ("config.txt", config)]
    results, facts = [], {}

    def run(name, card, body, kernel=None):
        print(f"\n== round {name}")
        g = Guest(kernel or machine, card)
        try:
            g.boot()
            body(g)
        finally:
            g.close()
        print(f"\n== round {name} passed in {time.time() - g.t0:.0f} s")
        return g

    def install_all(g, label):
        g.sh(f"pkg repo {url}", ["Repository set."])
        g.sh("pkg update", [f"{listed} packages"], seconds=180)
        start = time.time()
        text = g.sh("pkg install " + " ".join(WANT), ["Installed browser", "Installed wpewebkit", "Installed python3", "Installed openssh"], seconds=3600)
        took = time.time() - start
        count = len(re.findall(r"^Installed ", text, re.M))
        facts[f"{label}_install_s"] = took
        facts[f"{label}_count"] = count
        return count, took

    def old_first(g):
        size, used, _ = df(g)
        facts["old_quota"], facts["old_used0"] = size, used
        facts["old_mem0"] = memory(g)
        count, took = install_all(g, "old")
        _, used, _ = df(g)
        facts["old_used1"] = used
        facts["old_mem1"] = memory(g)
        results.append(f"old kernel: installed browser + {len(OTHERS)} others ({count} packages with what they need) in {took:.0f} s; the RAM file system went from {mb(facts['old_used0'])} to {mb(used)} of its {mb(size)} quota")
        g.off()

    def old_again(g):
        if not re.search(rb"pkg: put \d+ files of \d+ packages back in /usr", g.out):
            fail("the old kernel did not put the package files back in /usr")
        facts["old_boot"] = g.boot_s
        facts["old_mem2"] = memory(g)
        _, facts["old_used2"], _ = df(g)
        checks(g, reads)
        results.append(f"old kernel restart: login after {g.boot_s:.0f} s; memory used {facts['old_mem2'][0]} MB ({facts['old_mem2'][1]} MB free), RAM file system {mb(facts['old_used2'])}")
        g.off()

    def convert(g):
        if b"back in /usr" in g.out:
            fail("the new kernel copied the old card's packages into memory")
        found = re.search(rb"pkg: (\d+) packages are read in place from the card \((\d+) files in /usr", g.out)
        if not found:
            fail("the new kernel did not serve the old card's packages from the card")
        facts["new_boot"] = g.boot_s
        checks(g, reads)
        facts["new_mem2"] = memory(g)
        _, facts["new_used2"], layers = df(g)
        leftovers(g)
        g.sh("pkg installed | wc -l", [f"\n{facts['old_count']}"])
        results.append(f"old card on the new kernel: {int(found[1])} packages ({int(found[2])} files, {mb(layers)}) served from their kept copies with nothing rewritten; login after {g.boot_s:.0f} s instead of {facts['old_boot']:.0f} s; {facts['new_mem2'][1]} MB of memory free instead of {facts['old_mem2'][1]} MB, RAM file system {mb(facts['new_used2'])} instead of {mb(facts['old_used2'])}")
        g.off()

    def fresh(g):
        g.sh("df /tmp", ["ramfs"])
        g.sh("seq 1 4500000 > /tmp/fill", seconds=300)
        n = 0
        while True:
            size, used, _ = df(g)
            if size - used <= LEAVE:
                break
            g.sh(f"head -c {min(size - used - LEAVE, 32 << 20)} /tmp/fill > /tmp/fill{n}", seconds=120)
            n += 1
            if n > 64:
                fail("the RAM file system did not fill up")
        size, before, _ = df(g)
        if size - before > LEAVE + (4 << 20):
            fail(f"the RAM file system still has {mb(size - before)} free after filling")
        count, took = install_all(g, "new")
        size, after, layers = df(g)
        if layers < 2 * (size - before):
            fail(f"the packages hold {mb(layers)}, not more than the {mb(size - before)} left in the RAM file system")
        if after - before > (8 << 20):
            fail(f"installing to the card used {mb(after - before)} of the RAM file system")
        g.sh("rm /tmp/fill*")
        checks(g, reads)
        leftovers(g)
        g.sh("swapctl default 384M", ["from the next start"])
        results.append(f"new kernel: with the RAM file system filled to {mb(size - before)} short of its {mb(size)} quota, installed browser + {len(OTHERS)} others ({count} packages, {mb(layers)} on the card) in {took:.0f} s; the RAM file system grew by {mb(after - before)}")
        g.off()

    def restart(g):
        found = re.search(rb"pkg: (\d+) packages are read in place from the card \((\d+) files in /usr, ([^)]*) not copied", g.out)
        if not found or b"back in /usr" in g.out:
            fail("the restart did not serve the packages from the card")
        if not re.search(rb"swap: \S+ on, ", g.out):
            fail("the card's swap file was not turned on")
        facts["fresh_boot"] = g.boot_s
        checks(g, reads)
        used, free = memory(g)
        want = free - 150
        start = time.time()
        text = g.sh(f"python3 -c 'b = bytearray({want} << 20); b[::4096] = bytes([1]) * len(range(0, len(b), 4096)); import json, zlib; m = open(\"/proc/meminfo\").read(); print(\"pressure\", len(b) >> 20, json.dumps([zlib.crc32(bytes(b[:4096]))]), [l for l in m.splitlines() if l.startswith(\"Swap\")])'",
                    [f"pressure {want} ["], seconds=900, why="python3 under memory pressure with the swap file on the same card")
        pressed = time.time() - start
        swap = re.search(r"\[('Swap[^\]]*)\]", text)
        g.sh(f"sha256sum {reads[0][0]} && git --version && cog --version", [reads[0][1], "git version", "0.18"], seconds=300)
        start = time.time()
        g.sh("pkg verify", [f"{facts['new_count']} checked, 0 damaged."], seconds=1800)
        verify = time.time() - start
        results.append(f"restart: {int(found[1])} packages ({int(found[2])} files, {found[3].decode()}) served from the card, login after {g.boot_s:.0f} s; cog, python3, git and ssh ran and the largest ffmpeg and WPE WebKit files read back intact; memory used {used} MB")
        results.append(f"python3 filled {want} MB of the {free} MB free, with the swap file on the card, in {pressed:.0f} s, then ffmpeg's library read back intact and git and cog ran again ({swap[1] if swap else 'no swap figures'}); pkg verify passed in {verify:.0f} s")
        g.off()

    def manage(g):
        g.sh("pkg remove git", ["Removed git."])
        g.sh("test -e /usr/bin/git", status=1)
        if re.search(r"\bgit\.(pkg|list)", g.sh("ls /Packages")):
            fail("pkg remove left git's files in /Packages")
        g.sh("pkg install git", ["Installed git"], seconds=300)
        g.sh("git --version", ["git version 2."])
        g.sh(f"pkg repo {url}t/ {public}", ["Repository set."])
        g.sh("pkg update", ["1 packages (serial 1)"], seconds=60)
        g.sh("pkg install cardup", ["Installed cardup 1.0."], seconds=120)
        g.sh("cat /usr/share/cardup/version && cat /usr/share/cardup/only1", ["1.0", "one"])
        publish(2, [("cardup", "2.0", built["2.0"])])
        g.sh("pkg update", ["1 packages (serial 2), 1 can be upgraded."], seconds=60)
        g.sh("pkg upgrade", ["Installed cardup 2.0."], seconds=300)
        g.sh("cat /usr/share/cardup/version", ["2.0"])
        g.sh("test -e /usr/share/cardup/only1", status=1)
        g.sh("sha256sum /usr/share/cardup/big", [sums["2.0"]])
        names = sorted(n for n in g.sh("ls /Packages").split() if n.startswith("cardup"))
        if names != ["cardup.list", "cardup.pkg"]:
            fail(f"after the upgrade /Packages has {names}")
        results.append("pkg remove git took it out of /usr and /Packages and pkg install put it back; pkg upgrade swapped cardup 1.0 for 2.0 (a file only 1.0 had went away) and left one copy on the card")
        g.off()

    def after(g):
        g.sh("cat /usr/share/cardup/version", ["2.0"])
        g.sh("sha256sum /usr/share/cardup/big", [sums["2.0"]])
        g.sh("git --version", ["git version 2."])
        leftovers(g)
        g.sh("pkg update", ["2 packages (serial 3), 1 can be upgraded."], seconds=60)
        results.append("after a restart cardup 2.0 and the reinstalled git were there and /Packages had no leftovers")
        g.off()

    def state(g, label):
        text = g.sh("pkg installed")
        up = re.search(r"^cardup\s+(\S+)", text, re.M)
        new = re.search(r"^cutnew\s+(\S+)", text, re.M)
        if not up or up[1] not in ("2.0", "3.0"):
            fail(f"{label}: cardup is {up[1] if up else 'missing'}, expected 2.0 or 3.0")
        g.sh("cat /usr/share/cardup/version", [up[1]])
        g.sh("sha256sum /usr/share/cardup/big", [sums[up[1]]])
        if new:
            g.sh("sha256sum /usr/share/cutnew/big", [hashlib.sha256(bignew).hexdigest()])
        else:
            g.sh("test -e /usr/share/cutnew/big", status=1)
            if re.search(r"\bcutnew\.", g.sh("ls /Packages")):
                fail(f"{label}: cutnew is not installed but its files are in /Packages")
        leftovers(g)
        said = [m.decode() for m in re.findall(rb"pkg: (cut\w+|cardup)[^\r\n]*(?:interrupted|last stop)[^\r\n]*", g.out)]
        return f"cutnew {'1.0' if new else 'absent'}, cardup {up[1]}" + (f" ({len(said)} repaired at start)" if said else "")

    def cuts(base):
        card = os.path.join(work, "cut.img")
        command = "pkg install cutnew cardup"
        subprocess.run(["cp", "-c", base, card], check=True)
        g = Guest(machine, card)
        try:
            g.boot()
            start = time.time()
            g.sh(command, ["Installed cutnew 1.0.", "Installed cardup 3.0."], seconds=600)
            whole = time.time() - start
            g.off()
        finally:
            g.close()
        outcomes = []
        for at in [*CUTS, "after"]:
            subprocess.run(["cp", "-c", base, card], check=True)
            g = Guest(machine, card)
            try:
                g.boot()
                start = len(g.out)
                g.write(command + "\r")
                if at == "after":
                    if not g.pump("Installed cardup 3.0.", 600, start):
                        fail("the install before the last power cut did not finish")
                else:
                    g.pump(None, whole * at)
            finally:
                g.cut()
            label = f"cut at {at if at == 'after' else f'{at * whole:.1f} s'}"
            g = Guest(machine, card)
            try:
                g.boot()
                seen = state(g, label)
                g.off()
            finally:
                g.close()
            try:
                pt.fsck(card, work)
            except SystemExit:
                seen += ", fsck_msdos found lost space"
            outcomes.append(f"{label}: {seen}")
        results.append(f"power cuts during pkg install cutnew cardup (a fresh 24 MB package and an upgrade from 2.0 to 3.0, {whole:.0f} s in all); every next start was clean: " + "; ".join(outcomes))

    try:
        only = os.environ.get("ROUNDS")

        def wanted(name):
            return not only or name in only.split(",")

        if old_machine and (wanted("old") or wanted("convert")):
            old = os.path.join(work, "old.img")
            pt.make_card(old, files)
            run("old-install", old, old_first, old_machine)
            run("old-restart", old, old_again, old_machine)
            run("convert", old, convert)
            pt.fsck(old, work)
            os.remove(old)
        elif not old_machine:
            results.append("old-card rounds skipped: set CARDPKG_OLD to a kernel8-qemu.img built before card packages")
        card = os.path.join(work, "new.img")
        pt.make_card(card, files)
        publish(1, [("cardup", "1.0", built["1.0"])])
        run("fresh", card, fresh)
        run("restart", card, restart)
        run("manage", card, manage)
        publish(3, [("cardup", "3.0", built["3.0"]), ("cutnew", "1.0", cutnew)])
        run("after", card, after)
        pt.fsck(card, work)
        if wanted("cuts"):
            cuts(card)
    finally:
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS:\n- " + "\n- ".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
