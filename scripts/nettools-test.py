#!/usr/bin/env python3
import importlib.util
import os
import re
import select
import socket
import socketserver
import ssl
import struct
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
TIMEOUT = 900 * SLOW
PROMPT = "root@bramble:~# "
PACKAGES = ["traceroute", "netcat", "drill", "iperf3", "curl", "git"]
SUMMARIES = {
    "traceroute": "Trace the route packets take to a host",
    "netcat": "OpenBSD netcat",
    "drill": "DNS lookup tool from ldns",
    "iperf3": "Network throughput tester",
    "curl": "Transfer data with URLs, including https",
    "git": "Git version control",
}
PEER_MAC = bytes.fromhex("020000000077")
PEER = "10.0.2.77"
HOPS = {2: "10.0.2.78", 3: "10.0.2.79"}
ECHO_UDP = 7777
DNS_NAME = "test.bramble"
DNS_ANSWER = "192.0.2.55"
GUEST_PORT = 5001


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    acc = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while acc >> 16:
        acc = (acc & 0xFFFF) + (acc >> 16)
    return ~acc & 0xFFFF


def ipv4(src, dst, proto, body, ttl=64):
    head = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(body), 0, 0, ttl, proto, 0, socket.inet_aton(src), socket.inet_aton(dst))
    return head[:10] + struct.pack("!H", checksum(head)) + head[12:] + body


def icmp(kind, code, rest):
    m = struct.pack("!BBH", kind, code, 0) + rest
    return m[:2] + struct.pack("!H", checksum(m)) + m[4:]


class Router(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        probe.bind(("127.0.0.1", 0))
        self.qemu_port = probe.getsockname()[1]
        probe.close()
        self.ttls = []

    def send(self, dst_mac, packet):
        self.sock.sendto(dst_mac + PEER_MAC + b"\x08\x00" + packet, ("127.0.0.1", self.qemu_port))

    def run(self):
        while True:
            try:
                frame, _ = self.sock.recvfrom(65536)
            except OSError:
                return
            try:
                self.handle(frame)
            except (struct.error, IndexError):
                pass

    def handle(self, f):
        kind = f[12:14]
        if kind == b"\x08\x06" and socket.inet_ntoa(f[38:42]) == PEER:
            self.sock.sendto(f[6:12] + PEER_MAC + b"\x08\x06" + f[14:20] + b"\x00\x02" + PEER_MAC + f[38:42] + f[22:28] + f[28:32], ("127.0.0.1", self.qemu_port))
            return
        if kind != b"\x08\x00":
            return
        p = f[14:]
        ihl = (p[0] & 15) * 4
        total = struct.unpack("!H", p[2:4])[0]
        src, dst, ttl, proto = socket.inet_ntoa(p[12:16]), socket.inet_ntoa(p[16:20]), p[8], p[9]
        if dst != PEER:
            return
        p = p[:total]
        body = p[ihl:]
        guest = f[6:12]
        self.ttls.append((proto, ttl))
        if ttl <= 1:
            return
        if ttl in HOPS:
            self.send(guest, ipv4(HOPS[ttl], src, 1, icmp(11, 0, b"\0\0\0\0" + p[:ihl + 8])))
            return
        if proto == 1 and body[0] == 8:
            self.send(guest, ipv4(PEER, src, 1, icmp(0, 0, body[4:])))
        elif proto == 17:
            sport, dport = struct.unpack("!HH", body[:4])
            if dport == ECHO_UDP:
                data = body[8:]
                udp = struct.pack("!HHHH", dport, sport, 8 + len(data), 0) + data
                self.send(guest, ipv4(PEER, src, 17, udp))
            else:
                self.send(guest, ipv4(PEER, src, 1, icmp(3, 3, b"\0\0\0\0" + p[:ihl + 8])))


def dns_server():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))

    def run():
        while True:
            try:
                q, peer = sock.recvfrom(4096)
            except OSError:
                return
            ident, _, qd = struct.unpack("!HHH", q[:6])
            at, labels = 12, []
            while q[at]:
                labels.append(q[at + 1:at + 1 + q[at]].decode())
                at += 1 + q[at]
            question = q[12:at + 5]
            qtype = struct.unpack("!H", q[at + 1:at + 3])[0]
            name = ".".join(labels).lower()
            if name == DNS_NAME and qtype == 1:
                answer = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 3600, 4) + socket.inet_aton(DNS_ANSWER)
                reply = struct.pack("!HHHHHH", ident, 0x8180, 1, 1, 0, 0) + question + answer
            else:
                reply = struct.pack("!HHHHHH", ident, 0x8183, 1, 0, 0, 0) + question
            sock.sendto(reply, peer)

    threading.Thread(target=run, daemon=True).start()
    return sock


class Echo(socketserver.StreamRequestHandler):
    def handle(self):
        line = self.rfile.readline().strip()
        self.wfile.write(b"host got " + line + b"\n")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def https_server(root, work):
    key, cert = os.path.join(work, "key.pem"), os.path.join(work, "cert.pem")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", key, "-out", cert, "-days", "2", "-subj", "/CN=10.0.2.2"], check=True, capture_output=True)
    httpd = net.serve(root)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
    return httpd


class Guest(net.Guest):
    def __init__(self, qemu):
        super().__init__(qemu)
        self.deadline = time.time() + TIMEOUT

    def z(self, command, expect, why, seconds=60):
        if "'" in command:
            raise ValueError(command)
        return self.sh(f"zsh -c '{command}'", expect, why, seconds)

    def sh(self, command, expect, why, seconds=60):
        start = begin = len(self.out)
        self.write(command + "\r")
        for e in expect if isinstance(expect, list) else [expect]:
            if not self.pump(e, seconds, start):
                self.fail(why)
            start = self.out.index(e.encode(), start) + len(e)
        if not self.pump(PROMPT, seconds, start):
            self.fail(f"no prompt after: {why}")
        return self.out[begin:].decode(errors="replace")


def evidence(line):
    print(f"\n== {line}")


def main():
    pkgs, qemu = os.path.abspath(sys.argv[1]), sys.argv[2:]
    missing = [p for p in PACKAGES if not os.path.isfile(os.path.join(pkgs, p + ".pkg"))]
    if missing:
        raise SystemExit(f"FAIL: not built: {', '.join(missing)} (make nettools gitpkg)")
    work = tempfile.mkdtemp(prefix="bramble-nettools-")
    www = os.path.join(work, "www")
    os.makedirs(www)
    with open(os.path.join(www, "hello.txt"), "w") as f:
        f.write("hello over http\n")
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        for p in PACKAGES:
            version = open(os.path.join(pkgs, p + ".version")).read().strip()
            f.write(f"{p} {version} {os.path.join(pkgs, p + '.pkg')} {SUMMARIES[p]}\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, www, key, "100", "--info", os.path.join(HERE, "..", "sdk", "package-info.txt")], check=True)
    httpd = net.serve(www)
    secure = https_server(www, work)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    router = Router()
    router.start()
    dns = dns_server()
    echo = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Echo)
    threading.Thread(target=echo.serve_forever, daemon=True).start()
    fwd = free_port()
    hub = ["-netdev", f"user,id=u0,hostfwd=tcp:127.0.0.1:{fwd}-:{GUEST_PORT}",
           "-netdev", f"socket,id=s0,udp=127.0.0.1:{router.port},localaddr=127.0.0.1:{router.qemu_port}",
           "-netdev", "hubport,id=hp0,hubid=0", "-netdev", "hubport,id=hp1,hubid=0,netdev=u0", "-netdev", "hubport,id=hp2,hubid=0,netdev=s0"]
    args = []
    skip = False
    for a in qemu:
        if skip:
            skip = False
            continue
        if a == "-netdev":
            skip = True
            continue
        args.append(a.replace("netdev=n0", "netdev=hp0"))
    servers = (url, public, secure.server_address[1], httpd.server_address[1], dns.getsockname()[1], echo.server_address[1], fwd, router)
    try:
        for name, body in (("traceroute and nc", trace_and_nc), ("drill, iperf3 and curl", dns_perf_curl), ("git", git)):
            g = Guest(args + hub)
            began = time.time()
            try:
                g.login()
                prompt = time.time()
                body(g, *servers)
                if time.time() - prompt > 85:
                    print(f"\nnote: round {name} took {time.time() - prompt:.0f} s at the prompt; the test kernel stops after 90 s")
                g.finish()
            finally:
                g.close()
            print(f"\n== round {name} passed in {time.time() - began:.0f} s")
    finally:
        httpd.shutdown()
        secure.shutdown()
    print("\nPASS: installed traceroute, netcat, drill, iperf3, curl and git from a signed local mirror; traceroute (ICMP and UDP) through two simulated hops and to the user-net gateway, nc over loopback and to and from the host, nc -zu refused and open, drill against a test server and 10.0.2.3, iperf3 over loopback, curl over http and https, git clone, and pkg remove")


def install(g, url, public, names):
    g.sh(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not take the test repository")
    g.sh("pkg update", f"{len(PACKAGES)} packages (serial 100)", "pkg update did not read the test index")
    g.sh(f"pkg install {' '.join(names)}", f"Installed {names[-1]} ", f"pkg install {' '.join(names)} failed", 120)
    commands = ["nc" if n == "netcat" else n for n in names]
    out = g.sh(f"zsh -l -c 'whence -p {' '.join(commands)}'", f"/usr/bin/{commands[-1]}", "the tools are not on the zsh PATH")
    for c in commands:
        if f"/usr/bin/{c}" not in out:
            g.fail(f"zsh does not find {c} in /usr/bin: {out}")
    evidence(f"installed {', '.join(names)} from the signed mirror; zsh finds {', '.join(commands)} in /usr/bin by plain name")


def trace_and_nc(g, url, public, https_port, http_port, dns_port, echo_port, fwd, router):
    install(g, url, public, ["traceroute", "netcat"])
    g.z("traceroute -n -q 1 -w 2 -m 3 10.0.2.2", " 1 10.0.2.2  ", "traceroute did not reach the user-net gateway", 60)
    evidence("traceroute shows the gateway hop 10.0.2.2")
    for mode in ("", "-U "):
        del router.ttls[:]
        g.z(f"traceroute {mode}-n -q 1 -w 2 -m 6 {PEER}", [" 1 10.0.2.2  ", " 2 10.0.2.78  ", " 3 10.0.2.79  ", f" 4 {PEER}  "], f"traceroute {mode}did not show the gateway and the two simulated hops", 60)
        seen = sorted({t for _, t in router.ttls})
        if seen != [1, 2, 3, 4]:
            g.fail(f"the probes did not carry TTL 1 to 4: {seen}")
        evidence(f"traceroute {mode or '(ICMP) '}probes left with TTL {seen}; hops 10.0.2.2 (user-net), 10.0.2.78, 10.0.2.79, {PEER}")

    g.z("nc -h 2>&1 | head -1", "OpenBSD netcat", "nc is not OpenBSD netcat")
    g.z("nc -l 127.0.0.1 5000 > /tmp/got & sleep 1; echo over-loopback | nc -N 127.0.0.1 5000; wait; cat /tmp/got", "\nover-loopback", "nc did not carry a line over loopback", 30)
    g.z(f"echo from-guest | nc -N 10.0.2.2 {echo_port}", "host got from-guest", "nc did not talk to the host", 30)

    def knock():
        time.sleep(4)
        with socket.create_connection(("127.0.0.1", fwd), timeout=10) as s:
            s.sendall(b"from-host\n")

    threading.Thread(target=knock, daemon=True).start()
    g.z(f"nc -d -l {GUEST_PORT}", "from-host", "nc -l did not take a connection from the host", 40)
    g.z(f"nc -zu -w 2 {PEER} 9; echo refused=$?", "refused=1", "nc -zu did not see the port unreachable answer", 30)
    g.z(f"nc -zuv -w 2 {PEER} {ECHO_UDP}; echo open=$?", "open=0", "nc -zu called an open UDP port closed", 30)
    g.z(f"echo udp-round-trip | nc -u -w 2 {PEER} {ECHO_UDP}", "\nudp-round-trip", "nc -u did not get its datagram back", 30)
    evidence("nc: loopback, to the host, from the host, UDP refused (ICMP port unreachable) and open, UDP round trip")


def dns_perf_curl(g, url, public, https_port, http_port, dns_port, echo_port, fwd, router):
    install(g, url, public, ["drill", "iperf3", "curl"])
    g.z(f"drill -p {dns_port} @10.0.2.2 {DNS_NAME}", f"{DNS_NAME}.\t3600\tIN\tA\t{DNS_ANSWER}", "drill did not read the answer from the test server", 30)
    text = g.z("drill @10.0.2.3 example.com; echo drill=$?", "drill=", "drill against 10.0.2.3 did not finish", 40)
    if "rcode: NOERROR" in text and "ANSWER SECTION" in text:
        evidence("drill against 10.0.2.3 (QEMU's DNS, forwarding to the host's) answered example.com")
    else:
        print("\nnote: drill reached 10.0.2.3 but the host's DNS gave no answer for example.com (offline host?)")
    evidence("drill: answer from the test server")

    text = g.z("iperf3 -s -1 -p 5201 > /tmp/iperf-server.txt & sleep 2; iperf3 -c 127.0.0.1 -p 5201 -t 2; wait", ["Retr  Cwnd", "sender", "receiver", "iperf Done."], "iperf3 over loopback failed", 90)
    if "getsockopt" in text or "0.00 Bytes" in text:
        g.fail(f"iperf3 could not read TCP_INFO: {text}")
    cwnd = re.findall(r"sec\s+[\d.]+ \w?Bytes\s+[\d.]+ \w?bits/sec\s+\d+\s+([\d.]+ \w?Bytes)", text)
    evidence(f"iperf3 measured loopback; TCP_INFO gives it the retransmits and the congestion window ({', '.join(cwnd)})")

    g.z(f"curl -sS http://10.0.2.2:{http_port}/hello.txt", "hello over http", "curl over http failed", 30)
    g.z(f"curl -sS -k https://10.0.2.2:{https_port}/hello.txt", "hello over http", "curl over https (with -k) failed", 60)
    g.z(f"curl -sS https://10.0.2.2:{https_port}/hello.txt; echo curl=$?", "curl=60", "curl trusted a self-signed certificate", 60)
    g.z("curl -V; curl --manual | grep -c SYNOPSIS", "OpenSSL", "curl is not built with OpenSSL")
    g.z("man -w curl; ls /usr/share/curl", "cacert.pem", "the curl package files are missing")
    evidence("curl: http, https with OpenSSL, and a self-signed certificate refused against the bundled CA list")


def git(g, url, public, https_port, http_port, dns_port, echo_port, fwd, router):
    install(g, url, public, ["git"])
    g.sh("pkg list", "git 2.56.1", "pkg list does not show git")
    g.z("cd /tmp && git init -q a && git -C a -c user.email=t@bramble -c user.name=T commit -q --allow-empty -m first-commit && git clone -q a b && git -C b log --oneline", "first-commit", "git init, commit and a local clone failed", 120)
    g.sh("ls /usr/share/man/man1/git-clone.1.gz /usr/share/licenses/git", "COPYING", "the git man pages or licence are missing", 30)
    evidence("git from the package commits and clones (through /usr/libexec/git-core/git-upload-pack)")

    g.sh("pkg remove git; zsh -l -c 'whence -p git || echo git\"\"-gone'", "git-gone", "pkg remove git left git behind", 30)
    text = g.z("ls /usr/libexec/git-core; echo ls=$?", "ls=", "ls of git-core did not finish")
    if "git-upload-pack" in text.split("ls=$?", 1)[-1]:
        g.fail(f"pkg remove git left its helpers behind: {text}")
    evidence("pkg remove git took git and its helpers away")


if __name__ == "__main__":
    main()
