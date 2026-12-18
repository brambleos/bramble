#!/usr/bin/env python3
import base64
import hashlib
import http.server
import os
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
PROMPT = "root@bramble:~# "
ZSH = "glibc-zsh$ "
KERNEL_LINES = re.compile(r"(unknown system call \d+|crashed: [^\n]*|panic[^\n]*)")
ROOT = "usr/compat/debian"
LEAN = ("usr/share/i18n/charmaps", "usr/share/i18n/locales", "usr/lib/locale/en_GB.utf8", "usr/share/perl/5.40.1/unicore", "usr/lib/python3.13/test", "usr/lib/python3.13/pydoc_data", "usr/lib/python3.13/ensurepip", "usr/lib/python3.13/idlelib", "usr/lib/python3.13/tkinter", "usr/lib/python3.13/turtledemo", "usr/lib/python3.13/lib2to3", "usr/share/git-core/templates", "usr/share/gitweb", "usr/lib/git-core/mergetools", "usr/share/zoneinfo")
BODY = b"served to Debian curl on Bramble\n"
CARD = 2 << 30
PAGE = b'<!doctype html><html><head><title>Bramble glibc</title></head><body style="margin:0;background:#2a9d8f;color:#fff;font:40px sans-serif"><h1 id="h">Firefox on Bramble</h1><script>document.getElementById("h").textContent += " " + 6 * 7;</script></body></html>'
TEAL = (0x2A, 0x9D, 0x8F)
PREFS = [
    ("browser.shell.checkDefaultBrowser", False),
    ("browser.startup.page", 0),
    ("browser.startup.homepage_override.mstone", "ignore"),
    ("browser.aboutwelcome.enabled", False),
    ("browser.newtabpage.enabled", False),
    ("toolkit.telemetry.enabled", False),
    ("toolkit.telemetry.reportingpolicy.firstRun", False),
    ("datareporting.policy.dataSubmissionEnabled", False),
    ("datareporting.healthreport.uploadEnabled", False),
    ("app.update.enabled", False),
    ("app.normandy.enabled", False),
    ("extensions.update.enabled", False),
    ("extensions.getAddons.cache.enabled", False),
    ("extensions.systemAddon.update.enabled", False),
    ("browser.search.update", False),
    ("browser.region.update.enabled", False),
    ("browser.region.network.url", ""),
    ("browser.safebrowsing.update.enabled", False),
    ("browser.safebrowsing.malware.enabled", False),
    ("browser.safebrowsing.phishing.enabled", False),
    ("browser.safebrowsing.downloads.enabled", False),
    ("services.settings.server", "http://127.0.0.1:9/"),
    ("network.captive-portal-service.enabled", False),
    ("network.connectivity-service.enabled", False),
    ("network.http.http3.enable", False),
    ("network.predictor.enabled", False),
    ("network.dns.disableIPv6", True),
    ("security.OCSP.enabled", 0),
    ("dom.ipc.forkserver.enable", False),
    ("dom.ipc.processCount", 1),
    ("dom.ipc.processPrelaunch.enabled", False),
    ("fission.autostart", False),
    ("gfx.webrender.software", True),
]
START = 2048
SANDBOXED_RUN = r"""path=(@D@ $path)
s=/tmp/sb.txt
: > $s
HOME=/tmp MOZ_HEADLESS=1 MOZ_SANDBOX_LOGGING=1 timeout 900 firefox-esr --headless --no-remote --profile /tmp/p --screenshot /tmp/shot.png $1 > /tmp/ff.log 2>&1 &
ff=$!
while kill -0 $ff 2>/dev/null; do
  for f in /proc/<->/status(N); do
    t=$(<$f) 2>/dev/null
    if [[ $t == *$'\nSeccomp:\t2\n'* ]]; then
      n=${${t#Name:$'\t'}%%$'\n'*}
      k=(${(M)${(f)t}:#(NoNewPrivs|Seccomp|Seccomp_filters):*})
      print -r -- "sandboxed ${${f#/proc/}%/status} $n ${(j: :)k}" >> $s
    fi
  done
  sleep 1
done
wait $ff
st=$?
grep -a -i sandbox /tmp/ff.log | grep -a -v -e 'policy for' -e 'paths from' -e 'Parent path' > /tmp/notes.txt
echo st=$st
"""
SANDBOXED = re.compile(r"sandboxed (\d+) (.+?) NoNewPrivs:\s+1 Seccomp:\s+2 Seccomp_filters:\s+(\d+)")


def entry(name, data, mode):
    name = name.encode() + b"\0"
    fields = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0]
    head = b"070701" + b"".join(b"%08X" % f for f in fields) + name
    head += b"\0" * (-len(head) % 4)
    return head + data + b"\0" * (-len(data) % 4)


# The Wyse tree has no pre-built locales (the locale step needs a chroot, and
# Docker is not used for amd64): the guest builds the test locales with Debian's
# own localedef, so the sources for those stay in the archive and the rest go.
WYSE_TREE = [False]
WYSE_I18N = ("usr/share/i18n/locales/", "usr/share/i18n/charmaps/")
WYSE_LOCALE_FILES = {"pl_PL", "en_US", "en_GB", "i18n", "i18n_ctype", "iso14651_t1", "iso14651_t1_common", "translit_combining", "translit_neutral", "translit_circle", "translit_cjk_compat", "translit_cjk_variants", "translit_compat", "translit_font", "translit_fraction", "translit_narrow", "translit_small", "translit_wide", "translit_hangul", "translit_combining", "translit_ligatures", "translit_diphthongs"}


def dropped(rel, lean):
    if lean and WYSE_TREE[0]:
        if rel in ("usr/share/i18n/locales", "usr/share/i18n/charmaps"):
            return False
        if rel.startswith(WYSE_I18N):
            name = os.path.basename(rel)
            return name not in WYSE_LOCALE_FILES and name != "UTF-8.gz" and not name.startswith("translit_")
    return lean and any(rel == d or rel.startswith(d + "/") for d in LEAN)


def tree(out, name, root, lean=False):
    size = 0
    for here, dirs, files in os.walk(root):
        dirs.sort()
        rel = os.path.relpath(here, root)
        if rel != "." and dropped(rel, lean):
            dirs[:] = []
            continue
        out.write(entry(name if rel == "." else f"{name}/{rel}", b"", 0o040555))
        for f in sorted(files + [d for d in dirs if os.path.islink(os.path.join(here, d))]):
            path = os.path.join(here, f)
            st = os.lstat(path)
            if os.path.islink(path):
                out.write(entry(f"{name}/{os.path.relpath(path, root)}", os.readlink(path).encode(), 0o120777))
            elif os.path.isfile(path) and not dropped(os.path.relpath(path, root), lean):
                data = open(path, "rb").read()
                size += len(data)
                out.write(entry(f"{name}/{os.path.relpath(path, root)}", data, 0o100555 if st.st_mode & 0o111 else 0o100444))
    return size


MUSL_LOADER = {"pi3": "lib/ld-musl-aarch64.so.1", "virt": "lib/ld-musl-aarch64.so.1", "wyse": "lib/ld-musl-x86_64.so.1"}


def make_cpio(board, out_path, debian, tests, ports, ldso):
    lean = board != "virt"
    WYSE_TREE[0] = board == "wyse"
    with open(out_path, "wb") as out:
        if os.path.isfile(ldso):
            out.write(entry(MUSL_LOADER.get(board, "lib/ld-musl-aarch64.so.1"), open(ldso, "rb").read(), 0o100444))
        size = tree(out, "usr", ports)
        size += tree(out, "usr", os.path.join(tests, "usr"))
        size += tree(out, ROOT, debian, lean)
        out.write(entry("TRAILER!!!", b"", 0))
        out.write(b"\0" * (-out.tell() % 4096))
    print(f"glibc-test: {out_path}: {os.path.getsize(out_path) >> 20} MiB ({size >> 20} MiB of files{', lean tree' if lean else ''})")


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.prompt = PROMPT

    def pump(self, until, seconds, since=0):
        end = time.time() + seconds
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

    def login(self):
        if not self.pump("bramble login: ", 180):
            return "the kernel did not reach the login prompt"
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            return "no password prompt"
        self.write("root\r")
        if not self.pump(PROMPT, 15):
            return "root could not log in over the serial line"
        return None

    def run(self, command, seconds):
        start = len(self.out)
        self.write(command + "\r")
        ok = self.pump("\n" + self.prompt, seconds, start)
        return ok, self.out[start:].decode(errors="replace").replace("\r", "")

    def zsh(self):
        start = len(self.out)
        self.write("zsh -f +Z -i\r")
        time.sleep(2)
        self.write(f"unsetopt prompt_sp prompt_cr; PS1='{ZSH}'\r")
        self.prompt = ZSH
        return self.pump("\n" + ZSH, 30, start)

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


class Quiet(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200 if self.path == "/hello.txt" else 404)
        self.send_header("Content-Length", str(len(BODY)))
        self.end_headers()
        self.wfile.write(BODY)

    def log_message(self, *a):
        pass


def checks(port, board):
    d = "/usr/compat/debian/usr/bin"
    zsh = lambda s: "zsh -c '" + s.replace("'", "'\\''") + "'"
    out = [
        ("zsh runs Debian's ls", zsh(f"{d}/ls -l /usr/compat/debian | {d}/head -3; {d}/ls --version | {d}/head -1"), [r"lrwxrwxrwx .* bin -> usr/bin", r"ls \(GNU coreutils\) 9\.7"]),
        ("bash -c", zsh(f"{d}/bash -c 'echo bash $BASH_VERSION; a=(x y z); echo ${{#a[@]}} $((6*7)); type ls; for i in 1 2 3; do printf %s $i; done; echo'"), [r"bash 5\.2\.\d+\(1\)-release", r"\n3 42\n", r"ls is (/usr)?/bin/ls", r"\n123\n"]),
        ("python3 -c", zsh(f"{d}/python3 -c 'import sys, json, hashlib, sqlite3, threading, subprocess; print(\"py\", sys.version.split()[0]); print(json.dumps({{\"n\": [1, 2]}})); print(hashlib.sha256(b\"bramble\").hexdigest()[:12]); c = sqlite3.connect(\":memory:\"); print(\"sql\", c.execute(\"select 6*7\").fetchone()[0]); t = threading.Thread(target=print, args=(\"thread ok\",)); t.start(); t.join(); print(subprocess.run([\"/usr/bin/echo\", \"child ok\"], capture_output=True, text=True).stdout.strip())'"), [r"py 3\.13\.\d+", r'\{"n": \[1, 2\]\}', hashlib.sha256(b"bramble").hexdigest()[:12], r"sql 42", r"thread ok", r"child ok"]),
        ("perl -e", zsh(f"{d}/perl -MPOSIX -MList::Util=sum -e 'printf(\"perl %vd %d %s\\n\", $^V, sum(1..10), POSIX::strftime(\"%Y\", gmtime(0)))'"), [r"perl 5\.40\.\d+ 55 1970"]),
        ("git init and commit", zsh(f"cd /tmp && {d}/git init -q repo && cd repo && echo hello > a.txt && {d}/git add a.txt && {d}/git -c user.name=Test -c user.email=t@example.com commit -q -m first && {d}/git log --oneline | {d}/wc -l && {d}/git status --short | {d}/wc -l && {d}/git cat-file -p HEAD^{{tree}}"), [r"\n1\n0\n", r"100644 blob ce013625030ba8dba906f756967f9e9ca394464a\ta\.txt"]),
        ("curl to the host", zsh(f"{d}/curl -sS -m 30 --retry 15 --retry-all-errors --retry-delay 2 http://10.0.2.2:{port}/hello.txt; {d}/curl -sS -o /dev/null -w 'code %{{http_code}}\\n' http://10.0.2.2:{port}/nothing"), [re.escape(BODY.decode().strip()), r"code 404"]),
        ("locale and iconv", zsh(f"{d}/bash -c 'LC_ALL=pl_PL.UTF-8 {d}/date -d @0 +%B; LC_ALL=en_US.UTF-8 printf \"%'\"'\"'d\\n\" 1234567; echo zażółć | {d}/iconv -f UTF-8 -t ISO-8859-2 | {d}/od -An -tx1'"), [r"stycznia", r"1,234,567", r"7a 61 bf f3 b3 e6 0a"]),
        ("dpkg reads its database", zsh(f"{d}/dpkg-query -W -f '${{Package}} ${{Status}}\\n' libc6 bash; {d}/dpkg -S /usr/bin/bash"), [r"libc6 install ok installed", r"bash: /usr/bin/bash"]),
        ("glibc test program", "/usr/lib/glibctest/gtest", [r"gtest: all ok"]),
        ("timed waits take their time", "/usr/lib/glibctest/gwait", [r"gwait: all ok"]),
        ("writev longer than 64 KiB", "zsh -c '/usr/lib/glibctest/gwr; echo gwr-end'", [r"write 1 MiB -> 1048576", r"writev 2 MiB -> 2097152", r"pwrite 1 MiB at 5 MiB -> 1048576", r"size 6291456", r"gwr-end"]),
        ("timed sleeps under a waiting parent", "zsh -c '/usr/lib/glibctest/nsl; echo nsl-end'", [r"nsl: nanosleep r=0 took (2\d\d|3\d\d) ms", r"nsl: clock_nanosleep r=0 took", r"nsl-end"]),
        ("C++ exceptions and threads", "/usr/lib/glibctest/gexcept", [r"gexcept: 0 failed"]),
        ("glibc priority-inheriting and robust mutexes", "/usr/lib/glibctest/gpi", [r"gpi: all ok"]),
    ]
    if board == "wyse":
        # No locales were built into the tree (see WYSE_I18N): make them here with
        # Debian's own localedef, into /tmp/loc, which LOCPATH names.
        d2 = f"{d}/localedef"
        make = zsh("mkdir -p /tmp/loc; " + "; ".join(f"{d2} -i {i} -f UTF-8 /tmp/loc/{o}" for i, o in (("pl_PL", "pl_PL.UTF-8"), ("en_US", "en_US.UTF-8"))) + f"; test -s /tmp/loc/pl_PL.UTF-8/LC_COLLATE && test -s /tmp/loc/en_US.UTF-8/LC_NUMERIC && echo locales-made-$((1+1))")
        out.insert(6, ("localedef builds the test locales", make, [r"locales-made-2"]))
        out = [(n, c.replace("LC_ALL=", "LOCPATH=/tmp/loc LC_ALL="), w) for n, c, w in out]
        out = [(n, "zsh -c 'LOCPATH=/tmp/loc /usr/lib/glibctest/gtest'" if c == "/usr/lib/glibctest/gtest" else c, w) for n, c, w in out]
    return out


def run(board, qemu):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Quiet)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    seconds = {"virt": 240, "wyse": 900}.get(board, 600)
    guest = Guest(qemu)
    passed, failed, said = [], [], set()
    try:
        why = guest.login()
        if why:
            print(f"\nFAIL ({board}): {why}")
            return 1
        for name, command, want in checks(port, board):
            ok, text = guest.run(command, seconds)
            said |= set(KERNEL_LINES.findall(text))
            missing = [w for w in want if not re.search(w, text)]
            if ok and not missing:
                passed.append(name)
            else:
                failed.append((name, "no prompt came back" if not ok else "missing " + ", ".join(missing)))
            for line in text.splitlines():
                if line.startswith("BAD "):
                    failed.append((name, line))
        guest.run("poweroff", 30)
    finally:
        guest.close()
        server.shutdown()
    print(f"\n==== glibc on {board} ====")
    for n in passed:
        print(f"    ok   {n}")
    for n, why in failed:
        print(f"    BAD  {n}: {why}")
    for s in sorted(said):
        print("    kernel said: " + s)
    if failed:
        print(f"\nFAIL ({board}): {len(failed)} of the glibc checks failed")
        return 1
    print(f"\nPASS ({board}): Debian's ls, bash, python3, perl, git and curl, TLS, threads, C++ exceptions, locales, iconv and /proc work")
    return 0


def card(path):
    sectors = CARD // 512 - START
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(sectors), os.path.abspath(part)], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f, open(part, "rb") as p:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        shutil.copyfileobj(p, f, 1 << 24)
        f.truncate(CARD)
    os.remove(part)


def packages(board, pkgdir, qemu):
    tmp = tempfile.mkdtemp(prefix="bramble-glibc-pkg-")
    www = os.path.join(tmp, "www")
    os.makedirs(www)
    key = os.path.join(tmp, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "public", key], check=True, capture_output=True, text=True).stdout.strip()
    recipes = os.path.join(tmp, "recipes")
    with open(recipes, "w") as f:
        for line in open(os.path.join(pkgdir, "debian-base.recipes")):
            name, version, file, summary = line.split(None, 3)
            f.write(f"{name} {version} {os.path.abspath(os.path.join(pkgdir, file))} {summary}")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, www, key, "100"], check=True, capture_output=True)
    sd = os.path.join(tmp, "sd.img")
    card(sd)

    class Files(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **k):
            super().__init__(*a, directory=www, **k)

        def log_message(self, *a):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Files)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    guest = Guest(qemu + ["-drive", f"if=sd,format=raw,file={sd}"])
    failed, said = [], set()
    d = "/usr/compat/debian/usr/bin"
    try:
        why = guest.login() or (None if guest.zsh() else "zsh did not start on the console")
        if why:
            print(f"\nFAIL ({board}): {why}")
            return 1
        steps = [
            ("pkg repo", f"pkg repo http://10.0.2.2:{server.server_address[1]}/ {public}", [r"Repository set\."], 120),
            ("pkg install debian-base", "pkg install debian-base; echo st=$?", [r"st=0"], 2400),
            ("links made after the install", "ls -l /usr/compat/debian/bin /usr/compat/debian/usr/bin/awk", [r"bin -> usr/bin", r"awk -> mawk"], 60),
            ("installed bash and python3 run", f"zsh -c '{d}/bash -c \"echo bash \\$BASH_VERSION\"; {d}/python3 -c \"print(6*7)\"'", [r"bash 5\.2\.\d+", r"\n42\n"], 600),
            ("pkg verify", "pkg verify; echo st=$?", [r"st=0"], 900),
            ("pkg remove takes the links away", "pkg remove debian-base; ls /usr/compat/debian/bin; echo st=$?", [r"st=[1-9]"], 300),
        ]
        for name, command, want, seconds in steps:
            ok, text = guest.run(command, seconds)
            said |= set(KERNEL_LINES.findall(text))
            missing = [w for w in want if not re.search(w, text)]
            if not ok or missing:
                failed.append((name, "no prompt came back" if not ok else "missing " + ", ".join(missing)))
                break
            print(f"\nglibc-test: {name}: ok")
        try:
            guest.run("poweroff", 60)
        except BrokenPipeError:
            failed.append(("poweroff", "QEMU had already stopped"))
    finally:
        guest.close()
        server.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n==== glibc packages on {board} ====")
    for n, why in failed:
        print(f"    BAD  {n}: {why}")
    for s in sorted(said):
        print("    kernel said: " + s)
    if failed:
        print(f"\nFAIL ({board}): installing the Debian packages failed")
        return 1
    print(f"\nPASS ({board}): debian-base installs from a signed repository onto the card, its links appear, its programs run, pkg verify passes and pkg remove takes the links away")
    return 0


def png_pixels(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    at, idat, head = 8, b"", None
    while at < len(data):
        size, kind = struct.unpack(">I4s", data[at:at + 8])
        body = data[at + 8:at + 8 + size]
        if kind == b"IHDR":
            head = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
        at += 12 + size
    width, height, depth, colour, _, _, interlace = head
    if depth != 8 or colour not in (2, 6) or interlace:
        raise ValueError(f"PNG layout {depth}-bit colour type {colour} interlace {interlace}")
    bpp = 3 if colour == 2 else 4
    raw, stride, rows, prev = zlib.decompress(idat), width * bpp, [], bytearray(width * bpp)
    for y in range(height):
        kind, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if kind == 1:
                line[i] = (line[i] + a) & 255
            elif kind == 2:
                line[i] = (line[i] + b) & 255
            elif kind == 3:
                line[i] = (line[i] + (a + b) // 2) & 255
            elif kind == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line))
        prev = line
    return width, height, [row[x * bpp:x * bpp + 3] for row in rows for x in range(width)]


def firefox(out, debian, ports, ldso, qemu, sandbox=False):
    board = os.environ.get("GT_BOARD", "virt")
    tmp = tempfile.mkdtemp(prefix="bramble-glibc-firefox-")
    profile = os.path.join(tmp, "tests", "usr", "lib", "fftest")
    os.makedirs(profile)
    with open(os.path.join(profile, "user.js"), "w") as f:
        for key, value in PREFS:
            f.write(f"user_pref({key!r}, {str(value).lower() if isinstance(value, bool) else repr(value)});\n".replace("'", '"'))
    if sandbox:
        with open(os.path.join(profile, "sandboxed.zsh"), "w") as f:
            f.write(SANDBOXED_RUN.replace("@D@", f"/{ROOT}/usr/bin"))
    make_cpio(board, out, debian, os.path.join(tmp, "tests"), ports, ldso)
    stick = os.environ.get("GT_STICK")
    if stick:
        # The x86 boot has no -device loader path: pack the cpio onto a stick
        # the firmware hands to the kernel.
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkstick.py"), stick, "--size-mib", os.environ.get("GT_STICK_MIB", "1024"),
                        "EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi",
                        "bramble-wyse.img=build/wyse/bramble-wyse.img",
                        f"bramble-firmware.cpio={out}"], check=True)

    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200 if self.path == "/page.html" else 404)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(PAGE)))
            self.end_headers()
            self.wfile.write(PAGE)

        def log_message(self, *a):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    guest = Guest(qemu)
    d = f"/{ROOT}/usr/bin"
    failed, said, shot, boxed, notes = [], set(), None, [], []
    try:
        why = guest.login() or (None if guest.zsh() else "zsh did not start on the console")
        if why:
            print(f"\nFAIL (virt): {why}")
            return 1
        steps = [
            ("version", f"{d}/firefox-esr --version", [r"Mozilla Firefox 1\d\d\.\d+\.\d+esr"], 300),
            ("profile", f"{d}/mkdir -p /tmp/p && {d}/cp /usr/lib/fftest/user.js /tmp/p/ && echo made", [r"\nmade"], 60),
            ("headless screenshot", f"HOME=/tmp MOZ_HEADLESS=1 MOZ_DISABLE_CONTENT_SANDBOX=1 {d}/timeout 900 {d}/firefox-esr --headless --no-remote --profile /tmp/p --screenshot /tmp/shot.png http://10.0.2.2:{port}/page.html; echo st=$?", [r"st=0"], 1000),
            ("screenshot out", f"echo SHOT; {d}/base64 -w0 /tmp/shot.png; echo; echo END", [r"SHOT\n[A-Za-z0-9+/=]+\nEND"], 120),
        ]
        if sandbox:
            steps[2] = ("sandboxed screenshot", f"zsh -f /usr/lib/fftest/sandboxed.zsh http://10.0.2.2:{port}/page.html", [r"st=0"], 1000)
            steps.insert(3, ("sandbox", f"echo BOXED; {d}/sort -u /tmp/sb.txt; echo NOTES; {d}/head -40 /tmp/notes.txt; echo DONE", [r"BOXED\n(.*\n)*DONE"], 60))
        for name, command, want, seconds in steps:
            ok, text = guest.run(command, seconds)
            said |= set(KERNEL_LINES.findall(text))
            missing = [w for w in want if not re.search(w, text)]
            if not ok or missing:
                failed.append((name, "no prompt came back" if not ok else "missing " + ", ".join(missing)))
                break
            if name == "screenshot out":
                shot = base64.b64decode(re.search(r"SHOT\n([A-Za-z0-9+/=]+)\nEND", text).group(1))
            if name == "sandbox":
                part = text.split("BOXED\n", 1)[1]
                boxed = SANDBOXED.findall(part.split("NOTES\n", 1)[0])
                notes = [l for l in part.split("NOTES\n", 1)[1].split("\nDONE")[0].splitlines() if l.strip()]
            print(f"\nglibc-test: {name}: ok")
        guest.run("poweroff", 60)
    finally:
        guest.close()
        server.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    if shot is not None:
        with open(out + ".png", "wb") as f:
            f.write(shot)
        width, height, pixels = png_pixels(shot)
        teal = sum(1 for p in pixels if all(abs(p[i] - TEAL[i]) <= 6 for i in range(3)))
        white = sum(1 for p in pixels if min(p) >= 240)
        print(f"glibc-test: {out}.png is {width}x{height}: {100 * teal // len(pixels)}% the page's teal, {white} white text pixels")
        if teal < len(pixels) // 2 or white < 2000:
            failed.append(("screenshot", f"{teal} teal and {white} white pixels of {len(pixels)}"))
    if sandbox and not any("Web Co" in name for _, name, _ in boxed):
        failed.append(("sandbox", "no content process showed Seccomp: 2 in /proc/PID/status"))
    print("\n==== Firefox on virt ====")
    for n, why in failed:
        print(f"    BAD  {n}: {why}")
    for s in sorted(said):
        print("    kernel said: " + s)
    for pid, name, filters in boxed:
        print(f"    sandboxed: pid {pid} {name!r}: NoNewPrivs 1, Seccomp 2, {filters} filter(s)")
    for n in notes:
        print("    firefox: " + n)
    if failed:
        print(f"\nFAIL (virt): Firefox did not draw the page{' with its content sandbox on' if sandbox else ''}")
        return 1
    if sandbox:
        print("\nPASS (virt): Firefox ESR's content process runs under its seccomp-bpf sandbox (Seccomp: 2 in /proc/PID/status), and the page loads, runs its script and is drawn")
        return 0
    print("\nPASS (virt): Debian's Firefox ESR loads a page over HTTP, runs its script and saves a screenshot of it")
    return 0


def main():
    if len(sys.argv) >= 5 and sys.argv[1] == "pkg":
        return packages(sys.argv[2], sys.argv[3], sys.argv[4:])
    if len(sys.argv) >= 8 and sys.argv[1] == "cpio":
        make_cpio(*sys.argv[2:8])
        return 0
    if len(sys.argv) >= 7 and sys.argv[1] in ("firefox", "firefox-sandbox"):
        return firefox(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:], sys.argv[1] == "firefox-sandbox")
    if len(sys.argv) >= 4 and sys.argv[1] == "run":
        return run(sys.argv[2], sys.argv[3:])
    print("usage: glibc-test.py cpio BOARD OUT.cpio DEBIAN TESTS PORTS LDSO | run BOARD QEMU... | pkg BOARD PKGDIR QEMU... | firefox[-sandbox] OUT.cpio DEBIAN PORTS LDSO QEMU...")
    return 2


sys.exit(main())
