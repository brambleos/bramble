#!/usr/bin/env python3
import hashlib
import os
import random
import re
import select
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import time

# One factor for every budget (scripts/wyse-run.py passes it on the emulated
# x86; the Pi leaves it at 1).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
TIMEOUT = 900 * SLOW
PROMPT = b"root@bramble:~# "
EOT = "\x04"

APPS = [
    "awk", "sed", "xargs", "diff", "patch", "strings", "split", "truncate", "mktemp", "install", "cpio", "dd",
    "chown", "chgrp", "sha1sum", "dos2unix", "unix2dos", "fmt", "tsort", "uuencode", "uudecode", "base32", "link",
    "unlink", "iconv", "getconf", "uuidgen", "pgrep", "pkill", "kill", "killall", "time", "timeout", "watch", "nohup",
    "setsid", "nc", "less", "bc", "dc", "bzip2", "bunzip2", "bzcat", "xz", "unxz", "xzcat", "mkfifo", "nice",
]

OLD = b"alpha\nbeta\ngamma\ndelta\n"
NEW = b"alpha\nBETA\ngamma\ndelta\nepsilon\n"
LONG = b"".join(b"line %03d of the pager test\n" % i for i in range(1, 101))
MARKS = b"\x00\x01\x02bramble-marker-one\x00\xff\xfe\x03second-marker\x00\x10"


def blob():
    r = random.Random(5)
    noise = bytes(r.randrange(256) for _ in range(100000))
    text = b"".join(b"line %d of the text part\n" % i for i in range(5000))
    return noise + text


FILES = {"ports-old.txt": OLD, "ports-new.txt": NEW, "ports-long.txt": LONG, "ports-marks.bin": MARKS, "ports-blob.bin": blob()}
BLOB = hashlib.sha256(FILES["ports-blob.bin"]).hexdigest()


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def make_initrd(apps_dir, cpio):
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    missing = [a for a in APPS if not os.path.exists(os.path.join(apps_dir, a + ".app"))]
    if missing:
        fail(f"not built: {', '.join(a + '.app' for a in missing)} (make textports)")
    for a in APPS:
        shutil.copy(os.path.join(apps_dir, a + ".app"), stage)
    for name, data in FILES.items():
        with open(os.path.join(stage, name), "wb") as f:
            f.write(data)
    mkcpio = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mkcpio.py")
    subprocess.run([sys.executable, "-I", mkcpio, cpio, f"apps={stage}"], check=True)


class Upper(socketserver.StreamRequestHandler):
    def handle(self):
        self.wfile.write(self.rfile.readline().upper())


def serve():
    server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Upper)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_address[1]


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT
        self.checks = 0
        self.notes = []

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

    def wait(self, pattern, seconds, since):
        end = min(self.deadline, time.time() + seconds)
        while True:
            m = re.compile(pattern).search(self.out, since)
            if m or time.time() >= end or not self.read(0.05):
                return m

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def settle(self, seconds=0.3):
        end = time.time() + seconds
        while time.time() < end and self.read(0.05):
            pass

    def finish(self, command, start, seconds):
        m = self.wait(rb"end (\d+)\r\n", seconds, start)
        if not m:
            fail(f"'{command}' did not finish within {seconds} s")
        if not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"no prompt after '{command}'")
        echo = self.out.find(b"end $?", start)
        begin = self.out.find(b"\n", echo) if echo >= 0 else start
        return self.out[begin : m.start()].decode(errors="replace"), int(m.group(1))

    def judge(self, command, text, got, expect, status, absent):
        for e in expect:
            if isinstance(e, re.Pattern):
                if not e.search(text):
                    fail(f"'{command}' printed nothing matching {e.pattern!r}")
            elif e not in text:
                fail(f"'{command}' did not print {e!r}")
        for a in absent:
            if a in text:
                fail(f"'{command}' printed {a!r}")
        if got != status:
            fail(f"'{command}' ended with {got}, expected {status}")
        if "unknown system call" in text:
            fail(f"'{command}' made a system call Bramble does not have: {text.strip()!r}")
        self.checks += 1
        return text

    def check(self, command, expect, status=0, absent=(), seconds=90):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        text, got = self.finish(command, start, seconds)
        return self.judge(command, text, got, expect, status, absent)

    def typed(self, command, lines, expect, status=0, seconds=60):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        if not self.wait(re.escape(command.encode()) + rb"; echo end \$\?\r\n", 10, start):
            fail(f"'{command}' did not start")
        self.settle(0.8)
        for line in lines:
            self.send(line)
            self.settle(0.3)
        text, got = self.finish(command, start, seconds)
        return self.judge(command, text, got, expect, status, ())

    def screen(self, command, steps, status=0, seconds=30):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        for keys, want in steps:
            mark = len(self.out)
            if keys:
                self.send(keys)
            while want:
                m = self.wait(re.escape(want.encode()) + rb"|Press RETURN", seconds, mark)
                if not m:
                    fail(f"'{command}': no {want!r} after sending {keys!r}")
                if m.group() != b"Press RETURN":
                    break
                self.send("\r")
                mark = m.end()
        text, got = self.finish(command, start, seconds)
        return self.judge(command, text, got, [], status, ())

    def gap(self, command, works, note, keys="", seconds=5):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        m = self.wait(rb"end (\d+)\r\n", seconds, start)
        if not m:
            self.send(keys or EOT)
            m = self.wait(rb"end (\d+)\r\n", 20, start)
            if not m:
                self.send("\x03")
                m = self.wait(rb"end (\d+)\r\n", 20, start)
        if not m or not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"'{command}' could not be stopped")
        echo = self.out.find(b"end $?", start)
        begin = self.out.find(b"\n", echo) if echo >= 0 else start
        text = self.out[begin : m.start()].decode(errors="replace")
        if works(text, int(m.group(1))):
            print(f"\nnote: '{command}' works now; the gap below has been closed: {note}")
        else:
            self.notes.append(note)

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def text_tools(g):
    g.check("printf 'a b\\nc d\\n' > /tmp/ab; awk '{print $2}' /tmp/ab", ["b\r\nd\r\n"])
    g.typed("awk '{ print \"got\", $2 }'", ["a b\r", "c d\r", EOT], ["got b", "got d"])
    g.check("seq 1 10 > /tmp/ten; awk '$1 % 2 == 0 { s += $1 } END { print \"even sum\", s }' /tmp/ten", ["even sum 30"])
    g.check("awk 'BEGIN { printf \"%.5f\\n\", atan2(0, -1) }'", ["3.14159"])
    g.check("awk -F: 'NR == 1 { print \"first user\", $1 }' /etc/passwd", ["first user root"])
    g.check("awk 'BEGIN { system(\"echo from-system\") }'", ["from-system"])
    g.check("awk 'BEGIN { while ((\"printf \\\"a b\\\\nc d\\\\n\\\"\" | getline l) > 0) { split(l, f, \" \"); print \"piped\", f[2] } }'", ["piped b", "piped d"])
    g.check("printf 'one\\ntwo\\nthree\\n' > /tmp/ott; sed -n 2p /tmp/ott", ["two"], absent=["one\r", "three"])
    g.check("sed 's/two/TWO/;3d' /tmp/ott", ["one", "TWO"], absent=["three"])
    g.check("printf 'x=1\\n' > /tmp/s.txt; sed -i 's/1/2/' /tmp/s.txt; cat /tmp/s.txt", ["x=2"])
    g.check("cp /Applications/ports-old.txt /tmp/old.txt; diff /tmp/old.txt /Applications/ports-old.txt && echo no-diff", ["no-diff"])
    g.check("diff -u /tmp/old.txt /Applications/ports-new.txt > /tmp/p.diff", [], status=1)
    g.check("cat /tmp/p.diff", ["--- /tmp/old.txt", "+++ /Applications/ports-new.txt", "-beta", "+BETA", "+epsilon"])
    g.check("patch /tmp/old.txt /tmp/p.diff; cmp /tmp/old.txt /Applications/ports-new.txt && echo patched-same", ["patched-same"])
    g.check("patch -R /tmp/old.txt /tmp/p.diff; cmp /tmp/old.txt /Applications/ports-old.txt && echo reversed-same", ["reversed-same"])
    g.typed("xargs echo items", ["one two\r", "three\r", EOT], ["items one two three"])
    g.check("printf abc > /tmp/abc; sha1sum /tmp/abc", ["a9993e364706816aba3e25717850c26c9cd0d89d"])
    g.typed("xargs -n 1 sha1sum", ["/tmp/abc\r", EOT], ["a9993e364706816aba3e25717850c26c9cd0d89d  /tmp/abc"])
    g.check("strings -n 6 /Applications/ports-marks.bin", ["bramble-marker-one", "second-marker"])
    g.check("cd /tmp; split -l 4 ten part_; cat part_ac; ls part_a*; cd", ["9\r\n10", "part_aa", "part_ab", "part_ac"])
    g.check("printf 'one two three four five six\\n' > /tmp/w; fmt -w 12 /tmp/w", ["one two\r\nthree four\r\nfive six"])
    g.check("printf 'a b\\nb c\\n' > /tmp/ts; tsort /tmp/ts", ["a\r\nb\r\nc"])
    g.check("printf 'a\\r\\nb\\r\\n' > /tmp/d; dos2unix /tmp/d; wc -c /tmp/d; unix2dos /tmp/d; wc -c /tmp/d", ["4 /tmp/d", "6 /tmp/d"])
    g.check("uuencode /Applications/ports-old.txt x > /tmp/u; head -1 /tmp/u; uudecode -o /tmp/u2 /tmp/u; cmp /tmp/u2 /Applications/ports-old.txt && echo uu-same", ["begin ", "uu-same"])
    g.check("base32 /tmp/abc", ["MFRGG==="])
    g.check("iconv -f utf-8 -t utf-16le /tmp/abc | wc -c", ["\n6\r\n"])


def file_tools(g):
    g.check("truncate -s 5 /tmp/ott; wc -c /tmp/ott", ["5 /tmp/ott"])
    g.check("mktemp /tmp/tmp.XXXXXX", [re.compile(r"/tmp/tmp\.\w{6}\r\n")])
    g.check("mktemp -d", [re.compile(r"/tmp/tmp\.\w+\r\n")])
    g.check("install -D /Applications/ports-old.txt /tmp/inst/sub/f.txt; cat /tmp/inst/sub/f.txt", ["alpha", "delta"])
    g.check("install -d /tmp/inst/dir; ls /tmp/inst", ["dir"])
    g.check("dd if=/dev/zero of=/tmp/z bs=1024 count=64; wc -c /tmp/z", ["64+0 records out", "65536 /tmp/z"])
    g.check("dd if=/Applications/ports-old.txt bs=1 skip=6 count=4", ["beta"])
    g.check("chown 1000:1000 /tmp/z; chgrp 0 /tmp/z; ls -l /tmp/z", [" 1000 root "])
    g.check("echo gone > /tmp/un; unlink /tmp/un && echo unlinked", ["unlinked"])
    g.check("cd /tmp; mkdir -p cpd; echo c1 > cpd/f; echo c2 > cpd/g; cd", [])
    g.typed("cd /tmp; cpio -o -H newc -F /tmp/x.cpio; cd", ["cpd/f\r", "cpd/g\r", EOT], [])
    g.check("cd /tmp; cpio -t -F /tmp/x.cpio; cd", ["cpd/f", "cpd/g"])
    g.check("cd /tmp; rm -r cpd; cpio -i -d -F /tmp/x.cpio; cat cpd/f cpd/g; cd", ["c1\r\nc2"])


def process_tools(g, port):
    g.check("getconf PAGESIZE; getconf ARG_MAX", ["4096"])
    g.check("uuidgen", [re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}")])
    g.check("kill -l", ["SIGTERM", "SIGKILL"])
    g.check("kill -9 99999", ["No such process"], status=1)
    g.check("time sleep 1", [re.compile(r"real\s+1\.\d")])
    g.check("time awk 'BEGIN { for (i = 0; i < 300000; i++) x += i; print x }'", ["44999850000", "real"])
    g.check("timeout 5 echo in-time", ["in-time"])
    g.check("timeout 5 awk 'BEGIN { exit 3 }'", [], status=3)
    g.check("timeout 1 sleep 5", [], status=124)
    g.check("timeout 2 awk 'BEGIN { while (1) x++ }'", [], status=124)
    g.check("timeout -s KILL 1 awk 'BEGIN { while (1) x++ }'", [], status=137)
    g.check("setsid echo detached", ["detached"])
    g.check("rm -f nohup.out; nohup awk 'BEGIN { print \"from-nohup\" }'; cat nohup.out", ["from-nohup"])
    start = len(g.out)
    g.send("watch -n 1 date; echo end $?\r")
    for _ in range(2):
        m = g.wait(rb"Every 1\.0s: date", 20, start)
        if not m:
            fail("watch did not redraw every second")
        start = m.end()
    g.send("\x03")
    g.finish("watch -n 1 date", start, 20)
    g.checks += 1
    g.typed(f"nc 10.0.2.2 {port}", ["hello from bramble\r"], ["HELLO FROM BRAMBLE"])


def numbers(g):
    g.check("bc -l -e 's(1)'", [".84147098480789650665"])
    g.check("bc -e '2^100'", ["1267650600228229401496703205376"])
    g.check("bc -l -e 'scale=20; 4*a(1)'", ["3.14159265358979323844"])
    g.typed("bc -l", ["s(1)\r", "sqrt(2)\r", "quit\r"], [".84147098480789650665", "1.41421356237309504880"])
    g.check("dc -e '2 3 + p'", ["\n5\r\n"])


def compressors(g):
    g.check("cp /Applications/ports-blob.bin /tmp/blob; xz -9 -k /tmp/blob; ls /tmp/blob.xz", ["/tmp/blob.xz"])
    g.check("rm /tmp/blob; xz -d /tmp/blob.xz; sha256sum /tmp/blob", [BLOB])
    g.check("xz -k /tmp/blob; xz -t /tmp/blob.xz && xz -l /tmp/blob.xz", ["CRC64", "/tmp/blob.xz"])
    g.check("xzcat /tmp/blob.xz | sha256sum", [BLOB])
    g.check("rm /tmp/blob; unxz /tmp/blob.xz; sha256sum /tmp/blob", [BLOB])
    g.check("xz -d -c /Applications/ports-blob.bin", ["File format not recognized"], status=1)
    g.check("cp /Applications/ports-blob.bin /tmp/c; bzip2 -9 /tmp/c; bzip2 -t /tmp/c.bz2 && bunzip2 /tmp/c.bz2; sha256sum /tmp/c", [BLOB])
    g.check("bzip2 -k /tmp/c; bzcat /tmp/c.bz2 | sha256sum", [BLOB])
    g.check("rm /tmp/c; bzip2 -d -k /tmp/c.bz2; sha256sum /tmp/c", [BLOB])


def pager(g):
    g.screen("less /Applications/ports-long.txt", [
        ("", "line 001 of the pager test"),
        (" ", "line 030 of the pager test"),
        ("/line 077\r", "line 077 of the pager test"),
        ("G", "line 100 of the pager test"),
        ("q", None),
    ])
    g.screen("less -F /Applications/ports-old.txt", [("", "delta")])


def pipes(g):
    g.check("echo hi | awk '{print $1}'", ["\nhi\r\n"])
    g.check("printf 'a b\\nc d\\n' | awk '{print $2}'", ["b\r\nd\r\n"])
    g.check("awk '{print}' < /Applications/ports-old.txt", ["alpha\r\nbeta\r\ngamma\r\ndelta"])
    g.check("awk '{print NR, $0}' < /Applications/ports-old.txt | awk '{print $2}' | wc -l", [re.compile(r"\n\s*4\r\n")])
    g.check("awk 'BEGIN { for (i = 0; i < 200000; i++) print i }' | awk 'END { print NR, $1 }'", ["200000 199999"])
    g.check("cat /Applications/ports-blob.bin | xz -3 | xz -d | sha256sum", [BLOB])
    g.check("awk 'BEGIN { exit 3 }' | awk 'END { print \"after\" }'", ["after"])
    g.check("awk 'BEGIN { print \"last\" }' | awk '{ exit 4 }'", [], status=4)
    g.typed("awk '{ print toupper($0) }' | awk '{ print \"got\", $0 }'", ["abc\r", EOT], ["got ABC"])


def redirects(g):
    g.check("cp /Applications/ports-old.txt /tmp/q; xz -c /tmp/q > /tmp/q.xz; xz -t /tmp/q.xz && xz -dc /tmp/q.xz", ["alpha\r\nbeta", "delta"])
    g.check("less /Applications/ports-old.txt > /tmp/less.out; cat /tmp/less.out", ["alpha\r\nbeta\r\ngamma\r\ndelta"])
    g.check("xz -dc /Applications/ports-blob.bin > /tmp/xz.out; wc -c /tmp/xz.out", ["File format not recognized", "0 /tmp/xz.out"])
    g.check("xz -dc /Applications/ports-blob.bin 2> /tmp/xz.err; echo status $?", ["status 1"], absent=["recognized"])
    g.check("cat /tmp/xz.err", ["File format not recognized"])
    g.check("xz -dc /Applications/ports-blob.bin 2>&1 | awk '/recognized/ { print \"caught\" }'", ["caught"])
    g.check("xz -dc /Applications/ports-blob.bin > /tmp/both 2>&1; awk '/recognized/ { print \"in-file\" }' /tmp/both", ["in-file"], absent=["File format"])
    g.check("awk 'BEGIN { print \"one\" }' > /tmp/app.txt; awk 'BEGIN { print \"two\" }' >> /tmp/app.txt; cat /tmp/app.txt", ["one\r\ntwo"])
    g.check("awk 'BEGIN { print \"to-err\" > \"/dev/stderr\" }' 2>/dev/null; echo quiet", ["quiet"], absent=["to-err"])
    g.check("ls /nonexistent 2> /tmp/ls.err; cat /tmp/ls.err", ["No such file"])
    g.check("echo routed >&2 | wc -c", ["routed", re.compile(r"\n\s*0\r\n")])


def processes(g):
    g.check("pgrep -l sh", [re.compile(r"\d+ sh")])
    g.check("awk 'BEGIN { system(\"pgrep -l awk\") }'", [re.compile(r"\d+ awk")])
    g.check("awk 'BEGIN { system(\"pkill awk\"); print \"survived\" }'", [], status=143, absent=["survived"])
    g.check("awk 'BEGIN { \"pgrep awk\" | getline pid; system(\"kill -9 \" pid); print \"survived\" }'", [], status=137, absent=["survived"])
    g.check("awk 'BEGIN { system(\"killall -s HUP awk\"); print \"survived\" }'", [], status=129, absent=["survived"])
    g.check("awk 'BEGIN { \"pwd\" | getline d; print \"in\", d }'", ["in /root"])
    g.check("cd /tmp; awk 'BEGIN { system(\"pwd\") }'; cd", ["\n/tmp\r\n"])
    g.check("awk 'BEGIN { \"uuidgen\" | getline u; print \"len\", length(u) }'", ["len 36"])
    g.check("nc -w 1 192.0.2.1 9", [re.compile(r"[Tt]imeout")], status=1, seconds=10)
    g.check("nice -n 5 awk 'BEGIN { print \"niced\" }'", ["niced"])
    g.check("timeout 5 awk 'BEGIN { exit 7 }'", [], status=7)


def files_posix(g):
    g.check("install -m 755 /Applications/ports-old.txt /tmp/m755; ls -l /tmp/m755", ["-rwxr-xr-x"])
    g.check("install -m 600 /Applications/ports-old.txt /tmp/m600; ls -l /tmp/m600", ["-rw-------"])
    g.check("rm -rf /tmp/mt; mkdir /tmp/mt; mktemp -p /tmp/mt; ls -l /tmp/mt", ["-rw-------"])
    g.check("install -d -m 700 /tmp/priv; ls -ld /tmp/priv", ["drwx------"])
    g.check("awk 'BEGIN { print \"x\" > \"/tmp/created\" }'; ls -l /tmp/created", ["-rw-r--r--"])
    g.check("truncate -s 1M /tmp/big; wc -c /tmp/big", ["1048576 /tmp/big"])
    g.check("truncate -s 2000 /tmp/big; wc -c /tmp/big; xxd -s 1990 /tmp/big", ["2000 /tmp/big", "0000 0000"])
    g.check("echo l > /tmp/l1; link /tmp/l1 /tmp/l2; echo more >> /tmp/l2; cat /tmp/l1; ls -l /tmp/l1", ["l\r\nmore", " 2 root "])
    g.check("rm /tmp/l1; cat /tmp/l2; ln /tmp/l2 /tmp/l3; ls -l /tmp/l2; rm /tmp/l3; ls -l /tmp/l2", ["l\r\nmore", " 2 root ", " 1 root "])
    g.check("mkfifo /tmp/fifo; ls -l /tmp/fifo; test -p /tmp/fifo && echo is-fifo", ["prw-r--r--", "is-fifo"])
    g.check("awk 'BEGIN { print \"through the fifo\" > \"/tmp/fifo\" }' | awk '{ print \"read:\", $0 }' /tmp/fifo", ["read: through the fifo"])
    g.check("install /Applications/ports-blob.bin /tmp/cfr2; sha256sum /tmp/cfr2", [BLOB])
    g.check("pgrep -x nonexistent-name", [], status=1)


def main():
    apps_dir, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    make_initrd(apps_dir, cpio)
    port = serve()
    g = Guest(qemu)
    try:
        if not g.wait(rb"bramble login: ", 120, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 20, 0):
            fail("root could not log in over serial")
        text_tools(g)
        file_tools(g)
        process_tools(g, port)
        numbers(g)
        compressors(g)
        pager(g)
        pipes(g)
        redirects(g)
        processes(g)
        files_posix(g)
        start = len(g.out)
        g.send("poweroff\r")
        g.wait(rb"input test: done", 20, start)
        g.proc.wait(timeout=20)
        g.read(0.5)
        if g.proc.returncode != ISA_EXIT:
            fail(f"kernel exited with {g.proc.returncode}, expected {ISA_EXIT}")
        print()
        for n in g.notes:
            print(f"gap: {n}")
        print(f"\nPASS: {g.checks} checks on {len(APPS)} port apps (awk, toybox, less, bc, bzip2, xz), "
              f"xz -9 and bzip2 -9 round trips match sha256 {BLOB[:16]}, {len(g.notes)} kernel gaps noted")
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    sys.exit(main())
