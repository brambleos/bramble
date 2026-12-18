#!/usr/bin/env python3
import base64
import gzip
import hashlib
import http.client
import importlib.util
import os
import re
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")

# Scaled by scripts/wyse-run.py's factor; the Pi leaves it at 1.
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
TIMEOUT = 1200 * SLOW
ZSH = "ZT> "
SHARE = "/usr/share/nginx-test"
NEXT = "1.30.9.1"
WORDS = 4000
CLIENTS = 220
GUEST_PORTS = {"http": 80, "https": 443, "test": 8080, "stream": 8022}
FILES = [
    "usr/bin/nginx",
    "usr/etc/nginx/fastcgi.conf",
    "usr/etc/nginx/fastcgi_params",
    "usr/etc/nginx/koi-utf",
    "usr/etc/nginx/koi-win",
    "usr/etc/nginx/mime.types",
    "usr/etc/nginx/nginx.conf",
    "usr/etc/nginx/scgi_params",
    "usr/etc/nginx/uwsgi_params",
    "usr/etc/nginx/win-utf",
    "usr/lib/tmpfiles.d/nginx.conf",
    "usr/share/licenses/nginx/COMPONENTS",
    "usr/share/licenses/nginx/LICENSE",
    "usr/share/licenses/nginx/openssl-LICENSE.txt",
    "usr/share/licenses/nginx/pcre2-LICENCE.md",
    "usr/share/licenses/nginx/zlib-LICENSE",
    "usr/share/man/man8/nginx.8",
    "usr/share/nginx/html/50x.html",
    "usr/share/nginx/html/index.html",
]
LICENCES = {
    "LICENSE": "Redistribution and use in source and binary forms",
    "openssl-LICENSE.txt": "Apache License",
    "pcre2-LICENCE.md": "PCRE2",
    "zlib-LICENSE": "Jean-loup Gailly",
}
LICENCE_LINE = "BSD-2-Clause AND BSD-3-Clause WITH PCRE2-exception AND Apache-2.0 AND Zlib"

TEST_CONF = """server {{
    listen 8080;
    root {share}/www;
    keepalive_timeout 600;
    add_header X-Bramble-Config {mark} always;

    location /backend/ {{
        proxy_pass http://127.0.0.1:8081/;
        proxy_set_header Host backend.test;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }}

    location /private/ {{
        auth_basic "Bramble test";
        auth_basic_user_file {share}/htpasswd;
    }}

    location = /status {{
        stub_status;
    }}
}}

server {{
    listen 443 ssl;
    http2 on;
    server_name localhost;
    ssl_certificate {share}/cert.pem;
    ssl_certificate_key {share}/key.pem;
    root /usr/share/nginx/html;
}}
"""

BACKEND_CONF = """worker_processes 1;
pid /run/nginx-backend.pid;
error_log /var/log/nginx/backend-error.log;

events {
    use poll;
    worker_connections 64;
}

http {
    access_log off;

    server {
        listen 127.0.0.1:8081;

        location / {
            default_type text/plain;
            return 200 "backend saw $request_uri host=$host xff=$http_x_forwarded_for\\n";
        }
    }
}
"""

STREAM = """
stream {
    server {
        listen 8022;
        proxy_pass 127.0.0.1:8080;
    }
}
"""


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def evidence(line):
    print(f"\n== {line}")


def passed(results, line):
    results.append(line)
    evidence(f"ok: {line}")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class Guest(net.Guest):
    def __init__(self, qemu):
        super().__init__(qemu)
        self.deadline = time.time() + TIMEOUT

    def login(self):
        if not self.pump("bramble login: ", 180):
            self.fail("no login prompt")
        if not self.pump("dhcp: eth0 received an acknowledgement", 90):
            self.fail("no DHCP lease")
        time.sleep(1)
        start = len(self.out)
        self.write("root\r")
        if not self.pump("Password: ", 20, start):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump("root@bramble:~# ", 30, start):
            self.fail("root could not log in over the serial line")

    def zsh(self):
        start = len(self.out)
        self.write("zsh -f +Z -i\r")
        time.sleep(2)
        self.write(f"PS1='{ZSH}'\r")
        if not self.pump(ZSH, 30, start):
            self.fail("zsh did not start on the console")

    def z(self, command, want=(), why="", seconds=60, code=0):
        if len(command) > 180:
            raise ValueError(f"the console takes lines of up to 200 characters: {command}")
        start = len(self.out)
        self.write(command + '; echo "@@$?@@"\r')
        if not self.pump("@@\r\n", seconds, start) or not re.search(rb"@@(\d+)@@", self.out[start:]):
            self.fail(f"no end after {seconds} s: {why or command}")
        self.pump(ZSH, 10, start + self.out[start:].index(b"@@\r\n"))
        text = self.out[start:].decode(errors="replace")
        rc = int(re.search(r"@@(\d+)@@", text).group(1))
        if code is not None and rc != code:
            self.fail(f"{why or command}: exit {rc}, wanted {code}")
        for w in [want] if isinstance(want, str) else want:
            if w not in text:
                self.fail(f"{why or command}: no {w!r} in the output")
        return text

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("Shutting down.", 30, start):
            self.fail("poweroff did not start")
        self.write("exit\r")
        if not self.pump("input test: done", 60, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=30)
        self.pump(None, 1)


def get(port, path, headers=None, timeout=30, tls=None, method="GET"):
    if tls:
        c = http.client.HTTPSConnection("localhost", port, timeout=timeout, context=tls)
    else:
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    c.request(method, path, headers=headers or {})
    r = c.getresponse()
    body = r.read()
    c.close()
    return r.status, {k.lower(): v for k, v in r.getheaders()}, body


def wait_for(port, path, test, seconds, why, headers=None):
    end = time.time() + seconds
    last = None
    while time.time() < end:
        try:
            last = get(port, path, headers, timeout=10)
            if test(*last):
                return last
        except (OSError, http.client.HTTPException) as e:
            last = e
        time.sleep(0.5)
    fail(f"{why}: last answer {last!r:.300}")


def read_response(s):
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = s.recv(65536)
        if not chunk:
            raise ConnectionError("closed before the headers")
        data += chunk
    head, _, body = data.partition(b"\r\n\r\n")
    m = re.search(rb"content-length: *(\d+)", head, re.I)
    want = int(m.group(1)) if m else 0
    while len(body) < want:
        chunk = s.recv(65536)
        if not chunk:
            raise ConnectionError("closed in the body")
        body += chunk
    return head, body


def stage_files(work, pkg_root, usr, size):
    share = os.path.join(usr, SHARE.removeprefix("/usr/"))
    www = os.path.join(share, "www")
    os.makedirs(os.path.join(www, "private"))
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", os.path.join(share, "key.pem"), "-out", os.path.join(share, "cert.pem"),
                    "-days", "2", "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost"], check=True, capture_output=True)
    big = os.urandom(size)
    with open(os.path.join(www, "big.bin"), "wb") as f:
        f.write(big)
    words = "".join(f"word{i % 97} bramble nginx gzip line {i}\n" for i in range(WORDS)).encode()
    with open(os.path.join(www, "words.txt"), "wb") as f:
        f.write(words)
    with open(os.path.join(www, "index.html"), "w") as f:
        f.write("<!DOCTYPE html><title>test</title><p>nginx test site</p>\n")
    with open(os.path.join(www, "secret.txt"), "w") as f:
        f.write("only root may read this\n")
    with open(os.path.join(www, "private", "ok.txt"), "w") as f:
        f.write("behind basic auth\n")
    salt = os.urandom(8)
    ssha = base64.b64encode(hashlib.sha1(b"bramble-pass" + salt).digest() + salt).decode()
    with open(os.path.join(share, "htpasswd"), "w") as f:
        f.write(f"tester:{{SSHA}}{ssha}\n")
    for name, mark in (("test.conf", "one"), ("test2.conf", "two")):
        with open(os.path.join(share, name), "w") as f:
            f.write(TEST_CONF.format(share=SHARE, mark=mark))
    with open(os.path.join(share, "backend.conf"), "w") as f:
        f.write(BACKEND_CONF)
    vendor = open(os.path.join(pkg_root, "usr", "etc", "nginx", "nginx.conf")).read()
    with open(os.path.join(share, "user-nginx.conf"), "w") as f:
        f.write(vendor + STREAM)
    return big, words, os.path.join(share, "cert.pem")


def check_package(pkgs, work):
    root = os.path.join(work, "pkgroot")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgroot.py"), root, os.path.join(pkgs, "nginx.pkg")], check=True, capture_output=True)
    got = sorted(os.path.relpath(os.path.join(d, f), root) for d, _, fs in os.walk(root) for f in fs)
    if got != sorted(FILES):
        fail(f"the package files differ: extra {sorted(set(got) - set(FILES))}, missing {sorted(set(FILES) - set(got))}")
    lic = os.path.join(root, "usr", "share", "licenses", "nginx")
    for name, text in LICENCES.items():
        if text not in open(os.path.join(lic, name), errors="replace").read():
            fail(f"{name} does not read like its licence")
    for d, _, fs in os.walk(lic):
        for f in fs:
            body = open(os.path.join(d, f), errors="replace").read()
            if "GNU General Public License" in body or "GNU Lesser General Public" in body:
                fail(f"{f} mentions the GPL")
    info = open(os.path.join(HERE, "..", "sdk", "package-info.txt")).read()
    if f"nginx\tServers\t{LICENCE_LINE}\n" not in info:
        fail("sdk/package-info.txt has no Servers line for nginx with its licences")
    size = os.path.getsize(os.path.join(pkgs, "nginx.pkg"))
    evidence(f"nginx.pkg ({size} bytes) holds exactly the {len(FILES)} expected files; licences for nginx, PCRE2, OpenSSL and zlib, none GPL")
    return root, size


def next_package(pack, root, work):
    stage = os.path.join(work, "next")
    shutil.copytree(root, stage)
    conf = os.path.join(stage, "usr", "etc", "nginx", "nginx.conf")
    text = open(conf).read()
    if "keepalive_timeout 65;" not in text:
        fail("the vendor nginx.conf has no keepalive_timeout 65")
    with open(conf, "w") as f:
        f.write(text.replace("keepalive_timeout 65;", "keepalive_timeout 66;"))
    out = os.path.join(work, "nginx-next.pkg")
    subprocess.run([pack, "--kind", "files", stage, out, "--name", "nginx", "--version", NEXT], check=True, capture_output=True)
    return out


def publish(work, www, key, recipes, serial):
    path = os.path.join(work, f"recipes-{serial}")
    with open(path, "w") as f:
        for name, version, pkg, summary in recipes:
            f.write(f"{name} {version} {pkg} {summary}\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", path, www, key, str(serial), "--info", os.path.join(HERE, "..", "sdk", "package-info.txt")], check=True, capture_output=True)


def ps_nginx(g):
    text = g.z("ps -ef")
    rows = []
    for line in text.splitlines():
        f = line.split()
        if len(f) >= 8 and f[-1] == "nginx" and f[1].isdigit():
            rows.append((int(f[1]), int(f[2])))
    return rows


def workers(g, master):
    return sorted(p for p, pp in ps_nginx(g) if pp == master)


def master_pid(g):
    text = g.z("cat /run/nginx.pid")
    m = re.search(r"cat /run/nginx.pid[^\n]*\n(\d+)", text.replace("\r", ""))
    if not m:
        fail(f"no pid in /run/nginx.pid: {text!r}")
    return int(m.group(1))


def h2_get(port, cafile):
    ctx = ssl.create_default_context(cafile=cafile)
    ctx.set_alpn_protocols(["h2", "http/1.1"])
    with socket.create_connection(("127.0.0.1", port), timeout=30) as raw, ctx.wrap_socket(raw, server_hostname="localhost") as s:
        if s.selected_alpn_protocol() != "h2":
            fail(f"ALPN chose {s.selected_alpn_protocol()!r}, not h2")
        block = bytes([0x82, 0x84, 0x87, 0x41, 9]) + b"localhost"
        frame = lambda kind, flags, stream, payload: len(payload).to_bytes(3, "big") + bytes([kind, flags]) + stream.to_bytes(4, "big") + payload
        s.sendall(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n" + frame(4, 0, 0, b"") + frame(1, 5, 1, block))
        buf, status, body = b"", None, b""
        while True:
            while len(buf) < 9 or len(buf) < 9 + int.from_bytes(buf[:3], "big"):
                chunk = s.recv(65536)
                if not chunk:
                    fail("the HTTP/2 stream ended early")
                buf += chunk
            n = int.from_bytes(buf[:3], "big")
            kind, flags, stream, payload = buf[3], buf[4], int.from_bytes(buf[5:9], "big") & 0x7FFFFFFF, buf[9:9 + n]
            buf = buf[9 + n:]
            if kind == 4 and not flags & 1:
                s.sendall(frame(4, 1, 0, b""))
            if stream != 1:
                continue
            if kind == 1:
                status = payload[0]
            elif kind == 0:
                body += payload
            if flags & 1 and kind in (0, 1):
                return status, body


def concurrent(port, count):
    socks, retries = [], 0
    for _ in range(count):
        for attempt in range(40):
            try:
                s = socket.create_connection(("127.0.0.1", port), timeout=30)
                s.sendall(b"GET / HTTP/1.1\r\nHost: bramble\r\n\r\n")
                head, _ = read_response(s)
                if not head.startswith(b"HTTP/1.1 200"):
                    fail(f"connection {len(socks)} got {head[:60]!r}")
                socks.append(s)
                break
            except (ConnectionResetError, ConnectionError, socket.timeout) as e:
                retries += 1
                if isinstance(e, socket.timeout):
                    print(f"\nnote: connection {len(socks)} timed out")
                time.sleep(0.05)
        else:
            fail(f"could not open connection {len(socks)}")
    for s in socks:
        s.sendall(b"GET /index.html HTTP/1.1\r\nHost: bramble\r\n\r\n")
    ok = 0
    for s in socks:
        head, _ = read_response(s)
        ok += head.startswith(b"HTTP/1.1 200")
    return socks, ok, retries


def bench(port, path, seconds, clients):
    counts, errors, closes, dropped = [0] * clients, [], [0] * clients, []
    end = time.time() + seconds

    def run(i):
        s, served = None, 0
        while time.time() < end:
            try:
                if s is None:
                    s, served = socket.create_connection(("127.0.0.1", port), timeout=10), 0
                s.sendall(f"GET {path} HTTP/1.1\r\nHost: bramble\r\n\r\n".encode())
                head, _ = read_response(s)
                if head.startswith(b"HTTP/1.1 200"):
                    counts[i] += 1
                    served += 1
                else:
                    errors.append(head[:40])
                if re.search(rb"\r\nconnection: close\r\n", head + b"\r\n", re.I):
                    s.close()
                    s = None
            except OSError as e:
                if not served and isinstance(e, (ConnectionResetError, BrokenPipeError)):
                    closes[i] += 1
                elif served and isinstance(e, (BrokenPipeError, ConnectionResetError)):
                    dropped.append(f"{e!r} after {served} requests on the connection, {time.time() - end + seconds:.2f} s in")
                else:
                    errors.append(f"{e!r} after {served} requests on the connection, {time.time() - end + seconds:.2f} s in")
                s.close() if s else None
                s = None
        if s:
            s.close()
    threads = [threading.Thread(target=run, args=(i,)) for i in range(clients)]
    began = time.time()
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    return sum(counts) / (time.time() - began), errors, sum(closes), dropped


def fresh_rate(port, count):
    began = time.time()
    for _ in range(count):
        status, _, _ = get(port, "/", {"Connection": "close"})
        if status != 200:
            fail(f"a fresh connection got {status}")
    return count / (time.time() - began)


def main():
    pkgs, pack, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), sys.argv[3:]
    if not os.path.isfile(os.path.join(pkgs, "nginx.pkg")):
        fail(f"no nginx.pkg in {pkgs} (make nginxpkg)")
    work = tempfile.mkdtemp(prefix="bramble-nginx-")
    root, size = check_package(pkgs, work)
    usr = os.path.join(work, "initrd", "usr")
    os.makedirs(os.path.join(usr, "bin"))
    shutil.copy(os.environ["NGINX_TEST_ZSH"], os.path.join(usr, "bin", "zsh"))
    pi3 = "raspi3b" in qemu
    big, words, cafile = stage_files(work, root, usr, (256 << 10) if pi3 else (12 << 20))
    cpio = os.environ["NGINX_TEST_CPIO"]
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{usr}", f"system={os.environ['SYSTEM_DIR']}", f"daemons={os.environ['DAEMONS_DIR']}"], check=True)

    www = os.path.join(work, "www")
    os.makedirs(www)
    key = os.path.join(work, "repo.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    version = open(os.path.join(pkgs, "nginx.version")).read().strip()
    summary = "nginx web server"
    publish(work, www, key, [("nginx", version, os.path.join(pkgs, "nginx.pkg"), summary)], 100)
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"

    ports = {name: free_port() for name in GUEST_PORTS}
    fwd = ",".join(f"hostfwd=tcp:127.0.0.1:{ports[n]}-:{p}" for n, p in GUEST_PORTS.items())
    args, skip, netdev = [], False, False
    for a in qemu:
        if skip:
            skip = False
            args.append(a + "," + fwd if a.startswith("user,") else a)
            continue
        if a == "-netdev":
            skip = netdev = True
        args.append(a)
    if not netdev:
        args += ["-netdev", f"user,id=n0,{fwd}", "-device", "usb-net,netdev=n0"]
    tls = ssl.create_default_context(cafile=cafile)
    results = []
    g = Guest(args + ["-device", f"loader,file={cpio},addr={os.environ['NGINX_TEST_INITRD']},force-raw=on"])
    began = time.time()
    try:
        g.login()
        g.zsh()

        g.z(f"pkg repo {url} {public}", "Repository set.")
        g.z("pkg update", "1 packages (serial 100)")
        g.z("pkg install nginx", f"Installed nginx {version}. ({len(FILES)} files in /usr)", seconds=180)
        g.z("pkg info nginx", [f"Licence: {LICENCE_LINE}", f"Version: {version}"])
        listed = g.z("cat /Packages/nginx.list")
        for f in FILES:
            if f"\n{f}\r" not in listed:
                fail(f"/Packages/nginx.list does not list {f}")
        g.z("ls -l /etc/nginx; ls -ld /var/log/nginx /var/lib/nginx; grep _www /etc/passwd /etc/group",
            ["/etc/nginx -> /private/etc/nginx", "/var/log/nginx", "/var/lib/nginx", "_www:*:70:70:", "_www:x:70:"])
        g.z("cmp /etc/nginx/nginx.conf /usr/etc/nginx/nginx.conf && ls /etc/nginx/mime.types /usr/share/man/man8/nginx.8")
        g.z("nginx -V 2>&1", ["nginx version: nginx/1.30.9", "--with-http_ssl_module", "--with-http_v2_module", "--with-stream", "--with-http_stub_status_module", "--with-http_realip_module", "TLS SNI support enabled"])
        g.z("nginx -t 2>&1", "test is successful")
        passed(results, f"installed nginx {version} from the signed mirror: {len(FILES)} files, licence line, /etc/nginx -> /private/etc/nginx, log and temp folders, _www (uid 70)")

        g.z("launchctl print-disabled system", '"com.bramble.nginx" => disabled')
        g.z("launchctl print system/com.bramble.nginx", code=113)
        g.z("launchctl enable system/com.bramble.nginx")
        g.z("cat /root/Library/Preferences/com.bramble.launchd/disabled.plist", ["<key>com.bramble.nginx</key>", "<false/>"])
        g.z("for i in {1..40}; do launchctl kickstart -p system/com.bramble.nginx && break; sleep 0.5; done", "pid")
        status, headers, body = wait_for(ports["http"], "/", lambda s, h, b: s == 200, 30, "nginx did not answer on port 80 after launchctl kickstart")
        page = open(os.path.join(root, "usr", "share", "nginx", "html", "index.html"), "rb").read()
        if body != page or "nginx is running on Bramble" not in body.decode():
            fail("port 80 did not serve the welcome page")
        g.z("launchctl print system/com.bramble.nginx", ["state = running", "program = /usr/bin/nginx", "daemon off;"])
        master = master_pid(g)
        first = workers(g, master)
        if len(first) != 4:
            fail(f"worker_processes auto started {len(first)} workers on 4 cores: {first}")
        passed(results, f"launchctl enable + kickstart started nginx under launchd (master {master}, workers {first}); port 80 serves the welcome page")

        g.z(f"cp {SHARE}/user-nginx.conf /etc/nginx/nginx.conf")
        g.z(f"mkdir -p /etc/nginx/conf.d && cp {SHARE}/test.conf /etc/nginx/conf.d/test.conf")
        g.z(f"chmod 600 {SHARE}/www/secret.txt")
        g.z("nginx -t 2>&1 && nginx -s reload", "test is successful")
        g.z(f"nginx -c {SHARE}/backend.conf")
        wait_for(ports["test"], "/words.txt", lambda s, h, b: s == 200 and h.get("x-bramble-config") == "one", 20, "the test server on 8080 did not come up after reload")
        if master_pid(g) != master:
            fail("the master changed on reload")

        status, headers, body = get(ports["test"], "/big.bin")
        if status != 200 or hashlib.sha256(body).digest() != hashlib.sha256(big).digest():
            fail(f"big.bin came back as {status}, {len(body)} bytes, not the {len(big)} bytes sent")
        t0 = time.time()
        get(ports["test"], "/big.bin")
        rate = len(big) / (time.time() - t0) / (1 << 20)
        passed(results, f"a {len(big) >> 10} KiB file came back byte for byte (sendfile on), {rate * 1024:.0f} KiB/s through QEMU user net")

        status, headers, body = get(ports["test"], "/words.txt", {"Accept-Encoding": "gzip"})
        if status != 200 or headers.get("content-encoding") != "gzip" or gzip.decompress(body) != words or "Accept-Encoding" not in headers.get("vary", ""):
            fail(f"gzip: {status} {headers}")
        plain = get(ports["test"], "/words.txt")
        if plain[1].get("content-encoding") or plain[2] != words:
            fail("words.txt without Accept-Encoding came back encoded or changed")
        passed(results, f"gzip: {len(words)} bytes of text sent as {len(body)} gzip bytes, with Vary; plain without Accept-Encoding")

        status, headers, body = get(ports["https"], "/", tls=tls)
        if status != 200 or body != page:
            fail(f"https: {status}")
        status, body = h2_get(ports["https"], cafile)
        if status != 0x88 or body != page:
            fail(f"HTTP/2: status byte {status}, {len(body)} bytes")
        passed(results, "HTTPS with the test certificate (verified against it, TLS SNI localhost) and HTTP/2 over ALPN h2")

        status, headers, body = get(ports["test"], "/backend/hello?x=1")
        if status != 200 or body != b"backend saw /hello?x=1 host=backend.test xff=10.0.2.2\n":
            fail(f"proxy: {status} {body!r}")
        passed(results, f"reverse proxy to a second nginx on 127.0.0.1:8081 inside Bramble: {body.decode().strip()!r}")

        status, headers, body = get(ports["stream"], "/words.txt")
        if status != 200 or body != words or headers.get("x-bramble-config") != "one":
            fail(f"stream proxy: {status}")
        status, _, _ = get(ports["test"], "/private/ok.txt")
        bad, _, _ = get(ports["test"], "/private/ok.txt", {"Authorization": "Basic " + base64.b64encode(b"tester:wrong").decode()})
        good, _, gbody = get(ports["test"], "/private/ok.txt", {"Authorization": "Basic " + base64.b64encode(b"tester:bramble-pass").decode()})
        if (status, bad, good) != (401, 401, 200) or gbody != b"behind basic auth\n":
            fail(f"auth_basic: {status} {bad} {good}")
        secret, _, _ = get(ports["test"], "/secret.txt")
        if secret != 403:
            fail(f"a root-only file came back {secret}; the workers are not running as _www")
        passed(results, "stream proxy on 8022, auth_basic 401/401/200, and a root-only file gives 403 (workers run as _www)")

        t0 = time.time()
        socks, ok, retries = concurrent(ports["test"], CLIENTS)
        opened = time.time() - t0
        for attempt in range(4):
            try:
                status, _, body = get(ports["test"], "/status")
                break
            except socket.timeout:
                print(f"\nnote: /status timed out {attempt + 1} time(s), {time.time() - t0:.0f} s after the first connect")
        else:
            fail("/status did not answer while the keep-alive connections were open")
        active = int(re.search(rb"Active connections: (\d+)", body).group(1))
        if ok != CLIENTS or active < CLIENTS:
            fail(f"{ok} of {CLIENTS} keep-alive connections answered a second request; stub_status says {active} active")
        for s in socks:
            s.close()
        passed(results, f"{CLIENTS} keep-alive connections open at once, each answered twice ({opened:.0f} s for both rounds); stub_status counted {active} active ({retries} connects retried at QEMU's user net)")

        rps, errors, closes, dropped = bench(ports["http"], "/", 6, 8)
        if errors or len(dropped) > 2:
            fail(f"{len(errors)} errors and {len(dropped)} kept connections dropped in the benchmark: {(errors + dropped)[:5]}")
        if dropped:
            print(f"\nnote: kept connections dropped in the benchmark: {dropped}")
        fresh = fresh_rate(ports["http"], 200)
        passed(results, f"measured: {rps:.0f} requests/s with 8 keep-alive clients ({closes} connects retried at QEMU's user net, {len(dropped)} kept connections dropped), {fresh:.0f} requests/s with a new connection each")

        idle = []
        for _ in range(40):
            s = socket.create_connection(("127.0.0.1", ports["test"]), timeout=30)
            s.sendall(b"GET /words.txt HTTP/1.1\r\nHost: bramble\r\n\r\n")
            read_response(s)
            idle.append(s)
        slow = {}

        def download():
            s = socket.create_connection(("127.0.0.1", ports["test"]), timeout=60)
            s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
            s.sendall(b"GET /big.bin HTTP/1.1\r\nHost: bramble\r\nConnection: close\r\n\r\n")
            data = b""
            while True:
                chunk = s.recv(32768)
                if not chunk:
                    break
                data += chunk
                time.sleep(0.004)
            slow["data"] = data
        load = {"ok": 0, "bad": [], "lost": []}
        stop = threading.Event()

        def hammer():
            while not stop.is_set():
                try:
                    st, _, _ = get(ports["http"], "/", {"Connection": "close"}, timeout=20)
                    if st == 200:
                        load["ok"] += 1
                    else:
                        load["bad"].append(st)
                except (OSError, http.client.HTTPException) as e:
                    if pi3 and isinstance(e, (socket.timeout, ConnectionResetError, BrokenPipeError)):
                        load["lost"].append(repr(e))
                    else:
                        load["bad"].append(repr(e))
        t1, t2 = threading.Thread(target=download), threading.Thread(target=hammer)
        t1.start()
        t2.start()
        time.sleep(1.5)
        g.z(f"cp {SHARE}/test2.conf /etc/nginx/conf.d/test.conf && nginx -s reload")
        wait_for(ports["test"], "/words.txt", lambda s, h, b: h.get("x-bramble-config") == "two", 20, "the reloaded config did not take")
        t1.join(300)
        time.sleep(1)
        stop.set()
        t2.join(60)
        head, _, body = slow.get("data", b"").partition(b"\r\n\r\n")
        if not head.startswith(b"HTTP/1.1 200") or hashlib.sha256(body).digest() != hashlib.sha256(big).digest():
            fail(f"the download running across the reload broke: {head[:80]!r}, {len(body)} bytes")
        if load["bad"] or len(load["lost"]) > 3:
            fail(f"requests failed across the reload: {(load['bad'] + load['lost'])[:5]}")
        if load["lost"]:
            print(f"\nnote: requests lost on the emulated USB network during the reload: {load['lost']}")
        closed = 0
        for s in idle:
            s.settimeout(30)
            try:
                if s.recv(100) == b"":
                    closed += 1
            except OSError as e:
                fail(f"an idle keep-alive connection was not closed cleanly after the reload: {e!r}")
            s.close()
        new_workers = workers(g, master)
        if master_pid(g) != master or set(new_workers) & set(first) or len(new_workers) != 4:
            fail(f"after reload: master {master_pid(g)}, workers {new_workers} (before {first})")
        g.z("grep -c SIGHUP /var/log/nginx/error.log", "\n2\r")
        passed(results, f"nginx -s reload with a changed header while clients were connected: a {len(big) >> 10} KiB download finished intact, {load['ok']} requests during it all answered, {closed} idle keep-alive connections closed cleanly, master kept, new workers {new_workers}")
        first = new_workers

        g.z("mv /var/log/nginx/access.log /var/log/nginx/access.log.1 && kill -USR1 $(cat /run/nginx.pid)")
        wait_for(ports["http"], "/?after-usr1", lambda s, h, b: s == 200, 10, "nginx did not answer after USR1")
        time.sleep(1)
        g.z("grep -c after-usr1 /var/log/nginx/access.log; grep -c after-usr1 /var/log/nginx/access.log.1", "\n1\r\n0\r", code=None)
        g.z("grep -c SIGUSR1 /var/log/nginx/error.log", "\n1\r")
        passed(results, "kill -USR1 reopened the logs: the moved access.log.1 stopped growing and a new access.log took the next request")

        victim = first[0]
        g.z(f"kill -9 {victim}")
        end = time.time() + 20
        while True:
            now = workers(g, master)
            if victim not in now and len(now) == 4:
                break
            if time.time() > end:
                fail(f"the master did not replace worker {victim}: {now}")
            time.sleep(1)
        g.z("grep 'exited on signal 9' /var/log/nginx/error.log", f"worker process {victim} exited on signal 9")
        wait_for(ports["http"], "/", lambda s, h, b: s == 200, 10, "nginx did not answer after a worker was killed")
        passed(results, f"kill -9 of worker {victim}: the master started a new one ({sorted(set(now) - set(first))}) and kept serving")

        publish(work, www, key, [("nginx", NEXT, next_package(pack, root, work), summary)], 101)
        g.z("pkg upgrade", f"Installed nginx {NEXT}.", seconds=180)
        g.z("grep -c 'listen 8022' /etc/nginx/nginx.conf; grep -c 'keepalive_timeout 66' /usr/etc/nginx/nginx.conf /etc/nginx/nginx.conf", ["\n1\r", "/usr/etc/nginx/nginx.conf:1", "/etc/nginx/nginx.conf:0"], code=None)
        g.z("ls /etc/nginx/conf.d/test.conf && nginx -t 2>&1", "test is successful")
        wait_for(ports["http"], "/", lambda s, h, b: s == 200, 10, "nginx stopped serving across pkg upgrade")
        passed(results, f"pkg upgrade to {NEXT} replaced the vendor default in /usr/etc/nginx but kept the edited /etc/nginx/nginx.conf and conf.d")

        g.z("grep -c -F '[emerg]' /var/log/nginx/error.log; grep -c -F '[crit]' /var/log/nginx/error.log", "\n0\r\n0\r", code=None)
        g.z("launchctl bootout system/com.bramble.nginx", seconds=30)
        end = time.time() + 20
        while [p for p, pp in ps_nginx(g) if p == master or pp == master]:
            if time.time() > end:
                fail("nginx was still running 20 s after launchctl bootout")
            time.sleep(1)
        g.z("ls /run/nginx.pid 2>&1", "No such file", code=None)
        g.z("tail -3 /var/log/nginx/error.log", "exit")
        try:
            get(ports["http"], "/", timeout=5)
            fail("port 80 still answered after launchctl bootout")
        except (OSError, http.client.HTTPException):
            pass
        g.z("launchctl disable system/com.bramble.nginx && launchctl print-disabled system", '"com.bramble.nginx" => disabled')
        g.z(f"nginx -c {SHARE}/backend.conf -s quit")
        passed(results, "launchctl bootout stopped master and workers (SIGTERM), removed the pid file, closed port 80; launchctl disable recorded")

        g.z("pkg remove nginx", "Removed nginx.")
        if g.z("ls /usr/bin/nginx /etc/nginx 2>&1", code=None).count("No such file") != 2:
            fail("pkg remove left /usr/bin/nginx or /etc/nginx behind")
        g.z("grep -c 'listen 8022' /private/etc/nginx/nginx.conf", "\n1\r")
        g.z("pkg install nginx", f"Installed nginx {NEXT}.", seconds=180)
        g.z("ls -l /etc/nginx; grep -c 'listen 8022' /etc/nginx/nginx.conf", ["/etc/nginx -> /private/etc/nginx", "\n1\r"])
        passed(results, "pkg remove took /usr/bin/nginx and the /etc/nginx link away but kept /private/etc/nginx; installing again found the edited config")
        g.z("cat /proc/net/dev", code=None)
        g.finish()
    except (Exception, SystemExit):
        if g.proc.poll() is None:
            try:
                g.z("tail -25 /var/log/nginx/error.log", code=None, seconds=20)
                g.z("ps -ef", code=None, seconds=20)
            except (Exception, SystemExit):
                pass
        raise
    finally:
        g.close()
        httpd.shutdown()
    shutil.rmtree(work, ignore_errors=True)
    print(f"\n== nginx test passed in {time.time() - began:.0f} s")
    for r in results:
        print(f"  ok: {r}")
    print(f"\nPASS: nginx {version} ({size} bytes) from a signed local mirror, under launchd, on BOARD={'pi3' if pi3 else 'virt'}")


if __name__ == "__main__":
    main()
