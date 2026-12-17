#!/usr/bin/env python3
# Boot one Wyse stick in QEMU, pointed at the x86_64 repository the tree built, and prove the
# repository the guest reads is the one the host wrote: the guest installs git, zip and
# python3 from it, then a download whose byte does not match the signed checksum is refused
# with the checksum refusal and the correct file installs on the retry. One start of the
# machine, one root shell; the transcript is saved under run/ and scanned on the way out.
#
#   python3 -I scripts/wyse-repo-test.py [STICK]
#
# STICK defaults to build/wyse/stage3-stick.img, the stick scripts/wyse-boot-test.py is
# written against: build it first with `make BOARD=wyse test-stage3 STAGE3_ONLY=shell`.
# The repository is build/x86_64/catalog: build it first with scripts/x86-catalog.py.
# Run under tools/qemu-slot.py --limit; the wall clock is the run budget (boot plus the
# settle sleep, then downloads over the user-mode NIC).
import http.server
import importlib.util
import os
import re
import socketserver
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
CATALOG = os.path.join(ROOT, "build", "x86_64", "catalog")
STICK = os.path.join(ROOT, "build", "wyse", "stage3-stick.img")
RUN = os.path.join(ROOT, "run")

spec = importlib.util.spec_from_file_location("wyseboot", os.path.join(HERE, "wyse-boot-test.py"))
wb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wb)
ANSI = wb.ANSI

spec = importlib.util.spec_from_file_location("pkgrepo", os.path.join(HERE, "pkgrepo.py"))
pkgrepo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pkgrepo)


def pub_key():
    # The catalogue's key file holds the secret; the guest takes the public one,
    # derived the same way the lists are signed.
    secret = open(os.path.join(CATALOG, "..", "catalog.key")).read().strip()
    return pkgrepo.public_key(bytes.fromhex(secret)).hex()


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    faults = {}     # path -> (kind, param)
    fired = {}      # path -> count


class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **kw):
        super().__init__(*a, directory=CATALOG, **kw)

    def log_message(self, *a):
        pass

    def do_GET(self):
        path = self.path
        fault = Server.faults.get(path)
        if fault:
            # (kind, byte, skip): the first skip fetches of the path are clean, the
            # next one flips a single byte, and the rest are clean again. One fetch
            # per install attempt: the fault therefore lands on the attempt after
            # the skip, and the following attempt gets the true file.
            n = Server.fired.get(path, 0) + 1
            Server.fired[path] = n
            kind, param, skip = fault
            real = os.path.join(CATALOG, path.lstrip("/"))
            if os.path.exists(real) and kind == "corrupt" and n == skip + 1:
                # The header promises the true size; exactly one byte differs from
                # the file the list signed, so the guest's checksum check is what
                # ends the transfer, exactly like a bit flip on a bad line.
                data = open(real, "rb").read()
                data = data[:param] + bytes([data[param] ^ 0xFF]) + data[param + 1:]
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return
        super().do_GET()


def start_server():
    Server.faults = {"/x86_64/pool/git-2.56.1.app": ("corrupt", 500_000, 1)}
    Server.fired = {}
    srv = Server(("127.0.0.1", 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, f"http://10.0.2.2:{srv.server_address[1]}/"


def steps(url, key):
    # The sixty-second sleep before the first pkg call is the same one
    # wyse-archrepo-test.py uses: the accounts store and the DHCP lease both come
    # up well after the login prompt, and the repository fetch needs both.
    return [
        "sleep 60",
        f"pkg repo {url} {key}",
        "pkg update",
        "pkg install git",
        "git --version",
        "pkg install unzip",
        "pkg install zip",
        "zip -q /tmp/wrt.zip /etc/passwd && zip -T /tmp/wrt.zip",
        "pkg install python3",
        "python3 -c 'print(2**64-1)'",
        # A program of a package gets only the permissions its package names: this one needs the network.
        f"python3 -c 'import urllib.request as u; print(\"fetched\", u.urlopen(\"{url}x86_64/index\").status)'",
        "python3 -c 'import socket as s; l = s.create_server((\"127.0.0.1\", 0)); c = s.create_connection(l.getsockname()); a = l.accept()[0]; c.sendall(b\"served\"); print(a.recv(9).decode() * 2)'",
        "pkg remove git",
        "pkg install git",           # the corrupted download: refused
        "pkg install git",           # the correct file: it installs
        "git --version",
        "pkg verify",
        "echo wyse-repo-done",
    ]


def main():
    stick = sys.argv[1] if len(sys.argv) > 1 else STICK
    if not os.path.isdir(CATALOG):
        sys.exit(f"no repository at {CATALOG}; build it first: python3 -I scripts/x86-catalog.py")
    if not os.path.exists(stick):
        sys.exit(f"no such stick image: {stick}; build it first: make BOARD=wyse test-stage3 STAGE3_ONLY=shell")
    key = pub_key()

    os.makedirs(RUN, exist_ok=True)
    transcript = os.path.join(RUN, "wyse-repo-test.log")
    srv, url = start_server()
    try:
        wb.preflight()
        # run_boot types the login itself and then each bare line at the next root
        # prompt, so the send is the command list, one string each.
        wb.run_boot(stick, 1200, 4, 4, transcript, "virtio", 5.0, True, steps(url, key))
    finally:
        srv.shutdown()

    text = open(transcript, encoding="utf-8", errors="replace").read()
    lines = [ANSI.sub("", l).strip() for l in text.replace("\r", "").split("\n")]

    # A whole line is asked for where the typed command holds the same words: the
    # shell's echo of a command must not count as its answer.
    def has(pat):
        if isinstance(pat, str):
            return any(pat in l for l in lines)
        return any(pat.search(l) for l in lines)

    git_installed = sum(1 for l in lines if "Installed git 2.56.1." in l)
    checks = [
        ("the stick reached the login prompt", has("bramble login:")),
        ("pkg repo saved the repository", has("Repository set.")),
        ("pkg update read the x86_64 repository", has(re.compile(r"\d+ packages \(serial \d+\)"))),
        ("git installed from the repository", git_installed >= 1),
        ("git runs", has("git version 2.56.1")),
        ("zip installed", has("Installed zip 3.0.")),
        ("zip runs", has("test of /tmp/wrt.zip OK")),
        ("python3 installed", has("Installed python3 3.15.3.")),
        ("python3 runs", "18446744073709551615" in lines),
        ("python3 fetches over HTTP", "fetched 200" in lines),
        ("python3 listens and accepts", "servedserved" in lines),
        ("git removed before the fault", has("Removed git.")),
        ("the corrupted download was refused by the checksum", has("the download does not match the signed checksum; nothing was installed")),
        ("the retry installed git", git_installed >= 2),
        ("verify reports the installed packages clean", has("git 2.56.1: ok") and any(re.fullmatch(r"\d+ checked, 0 damaged\.", l.strip()) for l in lines)),
        ("the run finished", "wyse-repo-done" in lines),
    ]
    print(f"transcript: {transcript}")
    bad = 0
    for name, ok in checks:
        bad += not ok
        print(f"  [{'x' if ok else ' '}] {name}")
    if has("panic") or has("stack overflow"):
        bad += 1
        print("  [ ] a panic or stack overflow appeared in the transcript")
    for line in lines[-15:]:
        if line:
            print("  | " + line)
    if bad:
        print(f"\nFAIL: one start of the Wyse; {len(checks) - bad}/{len(checks) + 1} checks passed")
    else:
        print("\nPASS: one start of the Wyse; git, zip and python3 from the x86_64 repository, and the corrupted download refused and recovered")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
