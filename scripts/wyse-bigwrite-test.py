#!/usr/bin/env python3
"""A large download and a large copy on the Wyse's start-up stick: the bytes are right before
and after a restart, the file system is clean for the Mac's own checker, and the first core
is not held up by the stick while it writes.

usage: wyse-bigwrite-test.py [--mib N] [--measure] STICK

--measure prints the numbers and does not judge them (to compare with an older stick).
"""
import argparse, hashlib, http.server, importlib.util, os, re, shutil, struct, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("login", os.path.join(HERE, "wyse-login-test.py"))
login = importlib.util.module_from_spec(spec)
spec.loader.exec_module(login)
PROMPT = r"root@bramble:[^\n]*# "
ap = argparse.ArgumentParser()
ap.add_argument("stick")
ap.add_argument("--mib", type=int, default=48)
ap.add_argument("--measure", action="store_true")
A = ap.parse_args()


def body(mib):
    block = hashlib.sha256(b"bigwrite").digest()
    out = bytearray()
    for i in range(mib):
        seed = hashlib.sha256(block + i.to_bytes(4, "little")).digest()
        out += b"".join(hashlib.sha512(seed + bytes([k])).digest() * 64 for k in range(256))
    return bytes(out)


BODY = body(A.mib)
# The kernel's own aim is 10 ms; an emulated core beside others on one Mac is many times slower,
# and 750 small files in one copy were seen at 106 ms. Before the copies went in pieces it was 2.5 s.
LONGEST_US = 150_000
SUM = hashlib.sha256(BODY).hexdigest()


class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Length", str(len(BODY)))
        self.end_headers()
        try:
            self.wfile.write(BODY)
        except OSError:
            pass

    def log_message(self, *a):
        pass


def fsck(stick, work):
    """The stick's FAT partition, cut out and read by fsck_msdos, which changes nothing with -n."""
    with open(stick, "rb") as f:
        f.seek(512)
        head = f.read(512)
        if head[:8] != b"EFI PART":
            return None, "no GPT on the stick"
        lba, count, size = struct.unpack_from("<QII", head, 72)
        f.seek(lba * 512)
        table = f.read(count * size)
        verdicts = []
        for i in range(count):
            e = table[i * size:(i + 1) * size]
            if not any(e[:16]):
                continue
            first, last = struct.unpack_from("<QQ", e, 32)
            f.seek(first * 512)
            if f.read(512)[82:87] != b"FAT32":
                continue
            part = os.path.join(work, "part%d.img" % i)
            with open(part, "wb") as g:
                f.seek(first * 512)
                left = (last - first + 1) * 512
                while left:
                    got = f.read(min(left, 1 << 22))
                    if not got:
                        break
                    g.write(got)
                    left -= len(got)
            done = subprocess.run(["/sbin/fsck_msdos", "-n", part], capture_output=True, text=True)
            verdicts.append((done.returncode, done.stdout + done.stderr))
            os.unlink(part)
    return (bool(verdicts) and all(rc == 0 for rc, _ in verdicts)), "\n".join(t for _, t in verdicts)


def main():
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Server)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    url = f"http://10.0.2.2:{httpd.server_address[1]}"
    work, bad, m = tempfile.mkdtemp(prefix="wyse-bigwrite-"), 0, None

    def run(line, secs=60):
        at = len(m.text)
        m.type(line + "; echo status=$?")
        m.wait(r"\nstatus=\d+", secs)
        m.wait(PROMPT, 20)
        return "\n" + re.sub(r"root@bramble:[^\n]*?# ", "\n", m.text[at:])

    def row(ok, what, seen=""):
        nonlocal bad
        bad += login.check(ok, what)
        if not ok:
            print("      " + seen[-900:].replace("\n", "\n      "), flush=True)

    def boot(n):
        nonlocal m
        m = login.Machine(stick, work, n)
        m.wait(r"bramble login:", 240)
        m.type("root"); m.wait("Password:", 20)
        m.type("root"); m.wait(PROMPT, 40)
        m.pump(10)

    def speed(what, began, show=True):
        text = run("cat /proc/bramble/speed")
        worst = re.search(r"core0_worst pass_us (\d+)", text)
        dev = re.search(r"device_us read (\d+) (\d+) write (\d+) (\d+) flush (\d+) (\d+) queue (\d+) (\d+) progress (\d+) (\d+)", text)
        if show:
            print("      %s: %.1f s, worst pass of core 0 %s us, %s" % (what, time.monotonic() - began, worst and worst[1], dev and dev[0]), flush=True)
        return int(worst[1]) if worst else None, [int(v) for v in dev.groups()] if dev else None

    try:
        stick = os.path.join(work, "stick.img")
        shutil.copyfile(A.stick, stick)
        for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
            with open(os.path.join(work, name), "wb") as f:
                f.truncate(size)
        boot(0)
        print(run("mount; df -h").strip(), flush=True)
        _, before = speed("start-up", time.monotonic())

        began = time.monotonic()
        out = run(f"zsh -c 'wget -q -O /root/big {url}/big'", 900)
        worst, after = speed("download of %d MiB" % A.mib, began)
        row("status=0" in out, "the download ends well", out)
        if before and after and not A.measure:
            count = after[2] - before[2]
            # Every mebibyte used to cost two or more writes that core 0 waited for.
            row(count < A.mib, "core 0 waited for %d writes of its own during %d MiB" % (count, A.mib))
        out = run("sha256sum /root/big", 300)
        row(SUM in out, "its bytes are right", out)

        worsts = {}

        def timed(what, line, secs=900):
            speed("", 0, show=False)
            began = time.monotonic()
            # Through zsh, as in a Terminal window: the serial console's own commands are the
            # one place that cannot hand the core on.
            out = run("zsh -c '%s'" % line, secs)
            worsts[what] = speed(what, began)[0]
            return out

        out = timed("cp on the same volume", "cp /root/big /root/copy")
        row("status=0" in out, "a copy on the same volume ends well", out)
        out = timed("sha256sum", "sha256sum /root/copy")
        row(SUM in out, "and is right", out)
        out = timed("sync", "sync")
        timed("rm", "rm /root/copy")
        out = timed("cp to the FAT volume", "cp /root/big /Packages/copy.bin")
        row("status=0" in out, "a copy to the FAT volume ends well", out)
        out = run("sha256sum /Packages/copy.bin", 300)
        row(SUM in out, "and is right", out)
        out = timed("mv from the FAT volume", "mv /Packages/copy.bin /root/moved")
        row("status=0" in out, "moving it to the other volume ends well", out)
        out = run("sha256sum /root/moved; ls /Packages", 300)
        row(SUM in out and "copy.bin" not in out, "it is right there and gone here", out)
        out = timed("mv to the FAT volume", "mv /root/moved /Packages/moved.bin")
        run("mkdir /root/many; zsh -c 'cd /root/many; line=0123456789012345678901234567890123456789; for i in {1..750}; do for k in {1..50}; do echo $i $k $line; done > f$i; done'", 300)
        out = timed("cp -r of 750 small files", "cp -r /root/many /root/many2")
        out += run("cat /root/many/* | sha256sum; cat /root/many2/* | sha256sum; ls /root/many2 | wc -l", 120)
        sums = re.findall(r"\n([0-9a-f]{64})", out)
        row(len(sums) == 2 and sums[0] == sums[1] and re.search(r"\n\s*750\s*\n", out), "a folder of 750 small files is copied right", out)
        out = timed("cp to the memory volume", "cp /root/big /tmp/big; sha256sum /tmp/big; rm /tmp/big")
        row(SUM in out, "a copy into memory is right", out)
        out = run("cp /root/big /Packages/a.bin; cp /root/big /Packages/b.bin; cp /root/big /Packages/c.bin; cp /root/big /Packages/d.bin; cp /root/big /Packages/e.bin; rm /Packages/?.bin; ls /Packages", 900)
        row("No space left" in out and ".bin" in out, "a volume that is full is told, and the rest goes on", out)

        # A hole and a tail written into the middle of things, then shortened.
        run("head -c 1000000 /root/big > /root/part; tail -c 3000001 /root/big >> /root/part; head -c 70001 /root/big >> /root/part")
        want = hashlib.sha256(BODY[:1000000] + BODY[-3000001:] + BODY[:70001]).hexdigest()
        out = run("sha256sum /root/part", 60)
        row(want in out, "a file grown in three steps is right", out)
        if not A.measure:
            for what, us in worsts.items():
                row(us is not None and us < LONGEST_US, "%s: core 0 is held for %s us at most" % (what, us))
        run("sync")
        m.off()

        good, text = fsck(stick, work)
        if good is None:
            print("      fsck_msdos: " + text)
        else:
            row(good, "fsck_msdos finds nothing to mend on the stick", text)
        boot(1)
        out = run("sha256sum /root/big /root/part; ls -l /root", 300)
        row(SUM in out and want in out, "both files are right after a restart", out)
        row(" copy\n" not in out, "the deleted copy is gone", out)
        out = run("sha256sum /Packages/moved.bin", 300)
        row(SUM in out, "and so is the one on the FAT volume", out)
        m.off()
        print("%s: %d rows wrong" % ("FAIL" if bad else "PASS", bad))
        return 1 if bad else 0
    finally:
        if m and m.proc.poll() is None:
            m.proc.kill()
            m.proc.wait()
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
