#!/usr/bin/env python3
import hashlib
import os
import select
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SERVERS = os.path.join(HERE, "netfs")
CONTEXT = os.environ.get("NETFS_DOCKER_CONTEXT", "colima-bramble")
SMB_IMAGE = "bramble-netfs-samba"
NFS_IMAGE = "bramble-netfs-nfs"
SMB_A, SMB_B, NFS = "bnfs-smb-a", "bnfs-smb-b", "bnfs-nfs"
BIG = 20_000_000
# One factor for every budget (scripts/wyse-run.py passes it on the emulated
# x86; the Pi leaves it at 1).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
TIMEOUT = 900 * SLOW
BOOT_LINE = "net: eth0 52:54:00:12:34:56 10.0.2.15/24 via 10.0.2.2"
PROMPT = "# "
LAN = "192.0.2."
MDNS_MAC = bytes.fromhex("01005e0000fb")
FAKE_MAC = bytes.fromhex("020002000a0a")


def docker(*args, check=True):
    cmd = ["docker"] + (["--context", CONTEXT] if CONTEXT else []) + list(args)
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if check and r.returncode != 0:
        raise SystemExit(f"FAIL: {' '.join(cmd)}\n{r.stdout}")
    return r.stdout


def listening(name, port):
    for _ in range(120):
        out = docker("exec", name, "sh", "-c", "netstat -ltn 2>/dev/null || true", check=False)
        if f":{port} " in out:
            return
        time.sleep(0.5)
    raise SystemExit(f"FAIL: {name} did not listen on {port}")


def start_servers():
    docker("build", "-q", "-t", SMB_IMAGE, os.path.join(SERVERS, "samba"))
    docker("build", "-q", "-t", NFS_IMAGE, os.path.join(SERVERS, "nfs"))
    for n in (SMB_A, SMB_B, NFS):
        docker("rm", "-f", n, check=False)
    smb = os.path.join(SERVERS, "samba")
    for name, port, conf in ((SMB_A, 1445, "smb-default.conf"), (SMB_B, 1446, "smb-mandatory.conf")):
        docker("run", "-d", "--name", name, "-p", f"127.0.0.1:{port}:445", "-v", f"{smb}/{conf}:/etc/samba/run.conf:ro", "-v", f"{smb}/start.sh:/start.sh:ro", SMB_IMAGE, "/start.sh")
    docker("run", "-d", "--name", NFS, "-p", "127.0.0.1:10111:111", "-p", "127.0.0.1:2049:2049", "-p", "127.0.0.1:20048:20048", "-v", f"{SERVERS}/nfs/start.sh:/start.sh:ro", NFS_IMAGE, "/start.sh")
    for name in (SMB_A, SMB_B):
        listening(name, 445)
    listening(NFS, 2049)
    listening(NFS, 20048)
    print(f"servers: {SMB_A} on 127.0.0.1:1445, {SMB_B} (signing required) on 127.0.0.1:1446, {NFS} on 127.0.0.1:10111/2049/20048")


def stop_servers():
    for n in (SMB_A, SMB_B, NFS):
        docker("rm", "-f", n, check=False)
    print(f"servers stopped and removed: {SMB_A}, {SMB_B}, {NFS}")


def server_sha(name, path):
    return docker("exec", name, "sha256sum", path).split()[0]


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(["nice", "-n", "10"] + qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds * SLOW)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 4096)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def fail(self, why):
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=30):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if not self.pump(PROMPT, seconds, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def ok(self, command, why, seconds=30):
        return self.run(f"{command}; echo rc=$?", "rc=0\r\n", why, seconds)

    def login(self, dhcp=True):
        if dhcp and not self.pump(BOOT_LINE, 60):
            self.fail("no DHCP lease at boot")
        if not self.pump("bramble login: ", 60):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump("root@bramble:~# ", 20):
            self.fail("root could not log in over the serial line")

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("input test: done", 30, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=30)
        self.pump(None, 1)
        if self.proc.returncode != ISA_EXIT:
            self.fail(f"kernel exited with {self.proc.returncode}, expected {ISA_EXIT}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def evidence(line):
    print(f"\n== {line}")


def until_ok(g, command, expect, why, seconds):
    end = time.time() + seconds
    while time.time() < end:
        text = g.run(f"{command}; echo rc=$?", "rc=", why, 30)
        if "rc=0\r\n" in text and expect in text:
            return text
        time.sleep(2)
    g.fail(why)


def smb_part(g, digest):
    t0 = time.time()
    text = g.ok("smbutil view -g //10.0.2.2:1445", "smbutil view failed")
    for share in ("public", "private", "secure", "IPC$"):
        if share not in text:
            g.fail(f"smbutil view did not list {share}")
    evidence("share list over srvsvc NetShareEnumAll: public, private, secure, IPC$")

    g.ok("mount_smbfs //10.0.2.2:1445/public", "guest mount failed")
    g.run("echo hello from bramble > /Volumes/public/hello.txt; cat /Volumes/public/hello.txt", "\r\nhello from bramble\r\n", "guest write/read failed")
    if docker("exec", SMB_A, "cat", "/srv/public/hello.txt") != "hello from bramble\n":
        g.fail("the server did not get the guest file")
    evidence("guest share: written in the guest, read back on the server")

    g.ok("mount_smbfs //alice:wonderland@10.0.2.2:1445/private", "user mount failed")
    g.run("ls -l /Volumes/private", "big.bin", "the big file is not listed")
    t = time.time()
    g.ok("cp /Volumes/private/big.bin /tmp/big.bin", "copy out failed", 600)
    out_s = time.time() - t
    g.run("sha256sum /tmp/big.bin", digest, "copied-out checksum differs", 120)
    t = time.time()
    g.ok("cp /tmp/big.bin /Volumes/private/copy.bin", "copy in failed", 600)
    in_s = time.time() - t
    if server_sha(SMB_A, "/srv/private/copy.bin") != digest:
        g.fail("copied-in checksum differs on the server")
    evidence(f"SMB 20 MB copy out {out_s:.1f} s, in {in_s:.1f} s, sha256 {digest[:16]} matches both ways")

    g.ok("mv /Volumes/private/copy.bin /Volumes/private/renamed.bin", "rename failed")
    g.ok("mkdir /Volumes/private/folder && echo x > /Volumes/private/folder/x.txt && ls /Volumes/private/folder", "mkdir failed")
    g.ok("rm /Volumes/private/folder/x.txt && rmdir /Volumes/private/folder", "rmdir failed")
    g.ok("rm /Volumes/private/renamed.bin", "delete failed")
    listing = docker("exec", SMB_A, "ls", "/srv/private")
    if "renamed.bin" in listing or "copy.bin" in listing or "folder" in listing:
        g.fail(f"rename/delete did not reach the server: {listing}")
    evidence("SMB rename, mkdir, rmdir and delete seen on the server")

    text = g.run("mount_smbfs -N //alice:nope@10.0.2.2:1446/private /Volumes/bad; echo rc=$?", "rc=1", "a wrong password was accepted")
    if "not correct" not in text:
        g.fail("a wrong password gave no clear message")
    evidence("wrong password refused: the user name or password is not correct")

    g.ok("mount_smbfs -k //alice:wonderland@10.0.2.2:1446/private /Volumes/signed", "signing-required mount failed")
    g.run("echo signed > /Volumes/signed/s.txt; cat /Volumes/signed/s.txt", "\r\nsigned\r\n", "signed write failed")
    g.ok("mount_smbfs //alice:wonderland@10.0.2.2:1445/secure", "encrypted mount failed")
    g.ok("head -c 3000000 /tmp/big.bin > /Volumes/secure/part.bin", "encrypted write failed", 120)
    part = hashlib.sha256(BIG_DATA[:3000000]).hexdigest()
    if server_sha(SMB_A, "/srv/secure/part.bin") != part:
        g.fail("encrypted write differs on the server")
    g.run("sha256sum /Volumes/secure/part.bin", part, "encrypted read differs", 120)
    text = g.run("smbutil statshares -a", "secure", "statshares failed")
    if "signed" not in text.split("/Volumes/signed", 1)[1].split("\n", 1)[0]:
        g.fail("the signing-required share is not signed")
    if "encrypted" not in text.split("/Volumes/secure", 1)[1].split("\n", 1)[0]:
        g.fail("the encryption-required share is not encrypted")
    evidence("signing-required server signed; encryption-required share encrypted; 3 MB round trip matches")

    g.ok("umount /Volumes/signed", "umount failed")
    g.ok("mount_smbfs -N //alice@10.0.2.2:1446/private /Volumes/signed", "the keychain password was not used")
    g.run("ls -l /root/Library/Keychains", "-rw-------", "the keychain file is not mode 600")
    g.run("grep -c wonderland /root/Library/Keychains/network-shares; echo rc=$?", "rc=1", "the keychain holds the password in clear text")
    g.run("keychain list", "smb://10.0.2.2:1446\talice", "keychain list failed")
    evidence("keychain: password reused with -N, file mode 600, no clear text")

    g.run("open smb://alice@10.0.2.2:1446/private", "\r\n/Volumes/signed\r\n", "open did not return the existing mount")
    g.run("printf 'bobpassword1\\nbobpassword1\\n' | adduser bob", "uid 1000", "adduser failed")
    text = g.run("sudo -u bob cat /Volumes/private/big.bin; echo rc=$?", "rc=1", "another user could read a private mount")
    if "Permission denied" not in text:
        g.fail("another user was not refused with Permission denied")
    evidence("a second local user (bob) is refused on alice's share mounted by root")
    g.run("mount", "smb://alice@10.0.2.2:1445/private on /Volumes/private (smbfs", "mount did not list the share")

    docker("stop", "-t", "1", SMB_A)
    evidence("server bnfs-smb-a stopped")
    g.run("ls /Volumes/private; echo rc=$?", "Input/output error", "the volume still answered with the server stopped", 60)
    g.run("mount", "server connection interrupted", "the volume was not marked offline")
    if b"server connection interrupted" not in g.out:
        g.fail("no interruption message in the log")
    docker("start", SMB_A)
    listening(SMB_A, 445)
    t = time.time()
    until_ok(g, "ls /Volumes/private", "big.bin", "the volume did not come back", 90)
    if b"reconnected" not in g.out:
        g.fail("no reconnection message in the log")
    evidence(f"offline then recovered {time.time() - t:.1f} s after the server came back")

    g.ok("umount /Volumes/public /Volumes/private /Volumes/secure /Volumes/signed", "umount failed")
    text = g.run("ls /Volumes; mount", "ramfs on /", "listing after umount failed")
    if "smbfs" in text:
        g.fail("a share is still mounted")
    print(f"\nSMB part took {time.time() - t0:.0f} s")


def nfs_part(g, digest):
    t0 = time.time()
    g.run("showmount -e 10.0.2.2:10111", "/srv/nfs", "showmount failed")
    evidence("export list over MOUNT v3")
    g.ok("mount_nfs -o rpcport=10111 10.0.2.2:/srv/nfs", "nfs mount failed")
    g.run("cat /Volumes/nfs/readme.txt", "\r\nhello\r\n", "nfs read failed")
    g.run("touch /Volumes/nfs/rootfile; echo rc=$?", "rc=1", "root was not squashed")
    t = time.time()
    g.ok("cp /Volumes/nfs/pub/big.bin /tmp/nbig.bin", "nfs copy out failed", 600)
    out_s = time.time() - t
    g.run("sha256sum /tmp/nbig.bin", digest, "nfs copied-out checksum differs", 120)
    t = time.time()
    g.ok("cp /tmp/nbig.bin /Volumes/nfs/pub/copy.bin", "nfs copy in failed", 600)
    in_s = time.time() - t
    if server_sha(NFS, "/srv/nfs/pub/copy.bin") != digest:
        g.fail("nfs copied-in checksum differs on the server")
    owner = docker("exec", NFS, "stat", "-c", "%u", "/srv/nfs/pub/copy.bin").strip()
    if owner != "65534":
        g.fail(f"root's file is owned by {owner}, not nobody")
    evidence(f"NFS 20 MB copy out {out_s:.1f} s, in {in_s:.1f} s, sha256 matches; root squashed to 65534")
    g.ok("mv /Volumes/nfs/pub/copy.bin /Volumes/nfs/pub/renamed.bin", "nfs rename failed")
    g.ok("mkdir /Volumes/nfs/pub/d && rmdir /Volumes/nfs/pub/d", "nfs mkdir/rmdir failed")
    g.ok("rm /Volumes/nfs/pub/renamed.bin", "nfs delete failed")
    listing = docker("exec", NFS, "ls", "/srv/nfs/pub")
    if "renamed.bin" in listing or "copy.bin" in listing:
        g.fail(f"nfs rename/delete did not reach the server: {listing}")
    evidence("NFS rename, mkdir, rmdir and delete seen on the server")

    g.ok("sudo -u bob mount_nfs -o rpcport=10111 10.0.2.2:/srv/nfs /Volumes/bobnfs", "bob's nfs mount failed")
    g.ok("echo bob > /tmp/bob.txt && sudo -u bob cp /tmp/bob.txt /Volumes/bobnfs/home/bob/b.txt", "bob could not write his home")
    owner = docker("exec", NFS, "stat", "-c", "%u:%g", "/srv/nfs/home/bob/b.txt").strip()
    if owner != "1000:1000":
        g.fail(f"bob's file is owned by {owner}")
    evidence("AUTH_SYS: bob (uid 1000) wrote his home on the server as 1000:1000")
    g.ok("umount /Volumes/bobnfs", "umount bobnfs failed")

    docker("stop", "-t", "1", NFS)
    evidence("server bnfs-nfs stopped")
    g.run("ls /Volumes/nfs/pub; echo rc=$?", "Input/output error", "the nfs volume still answered with the server stopped", 60)
    g.run("mount", "server connection interrupted", "the nfs volume was not marked offline")
    docker("start", NFS)
    listening(NFS, 2049)
    t = time.time()
    until_ok(g, "cat /Volumes/nfs/readme.txt", "hello", "the nfs volume did not come back", 90)
    evidence(f"NFS offline then recovered {time.time() - t:.1f} s after the server came back")
    g.ok("umount /Volumes/nfs", "nfs umount failed")
    print(f"\nNFS part took {time.time() - t0:.0f} s")


def checksum16(data):
    if len(data) % 2:
        data += b"\0"
    s = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while s >> 16:
        s = (s & 0xFFFF) + (s >> 16)
    return ~s & 0xFFFF


def dns_name(out, name, table):
    labels = name.rstrip(".").split(".")
    for i in range(len(labels)):
        rest = ".".join(labels[i:]).lower()
        if rest in table:
            out += struct.pack("!H", 0xC000 | table[rest])
            return out
        if len(out) < 0x3FFF:
            table[rest] = len(out)
        b = labels[i].encode()
        out += bytes([len(b)]) + b
    return out + b"\0"


def rr(out, table, name, kind, ttl, rdata_fn):
    out = dns_name(out, name, table)
    out += struct.pack("!HHI", kind, 0x8001, ttl)
    at = len(out)
    out += b"\0\0"
    out = rdata_fn(out)
    out[at:at + 2] = struct.pack("!H", len(out) - at - 2)
    return out


FAKE = {
    "Test NAS": {"host": "testnas.local", "ip": LAN + "10", "smb": 445, "nfs": 2049, "path": "/export", "model": "Xserve"},
    "Office PC": {"host": "office-pc.local", "ip": LAN + "11", "smb": 445},
}


def answer(questions):
    out = bytearray(struct.pack("!HHHHHH", 0, 0x8400, 0, 0, 0, 0))
    table = {}
    count = 0

    def ptr(target):
        return lambda o: dns_name(o, target, table)

    def srv(port, target):
        return lambda o: dns_name(o + struct.pack("!HHH", 0, 0, port), target, table)

    def txt(items):
        return lambda o: o + b"".join(bytes([len(i)]) + i.encode() for i in items) if items else o + b"\0"

    def a(ip):
        return lambda o: o + socket.inet_aton(ip)

    for qname, qtype in questions:
        q = qname.lower()
        for name, s in FAKE.items():
            for kind in ("smb", "nfs", "device-info"):
                svc = f"_{kind}._tcp.local"
                inst = f"{name}.{svc}"
                if kind == "device-info" and "model" not in s or kind in ("smb", "nfs") and kind not in s:
                    continue
                if q == svc and qtype in (12, 255):
                    out = rr(out, table, svc, 12, 4500, ptr(inst))
                    count += 1
                if (q == svc and qtype in (12, 255)) or (q == inst.lower() and qtype in (33, 16, 255)):
                    if kind == "device-info":
                        out = rr(out, table, inst, 16, 4500, txt([f"model={s['model']}"]))
                        count += 1
                        continue
                    out = rr(out, table, inst, 33, 120, srv(s[kind], s["host"]))
                    out = rr(out, table, inst, 16, 4500, txt([f"path={s['path']}"] if kind == "nfs" else []))
                    out = rr(out, table, s["host"], 1, 120, a(s["ip"]))
                    count += 3
            if q == s["host"] and qtype in (1, 255):
                out = rr(out, table, s["host"], 1, 120, a(s["ip"]))
                count += 1
    out[6:8] = struct.pack("!H", count)
    return bytes(out) if count else None


def questions_of(m):
    def name(at):
        labels = []
        jumps = 0
        while True:
            n = m[at]
            if n & 0xC0 == 0xC0:
                at = ((n & 0x3F) << 8) | m[at + 1]
                jumps += 1
                if jumps > 16:
                    raise ValueError
                continue
            if n == 0:
                return ".".join(labels), at + 1
            labels.append(m[at + 1:at + 1 + n].decode(errors="replace"))
            at += 1 + n

    qd = struct.unpack("!H", m[4:6])[0]
    at = 12
    qs = []
    for _ in range(qd):
        n, at = name(at)
        qtype, qclass = struct.unpack("!HH", m[at:at + 4])
        at += 4
        qs.append((n, qtype, qclass))
    return qs


class FakeLan:
    def __init__(self):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        probe.bind(("127.0.0.1", 0))
        self.qemu_port = probe.getsockname()[1]
        probe.close()
        self.queries = []
        self.other = 0
        self.stop = False
        threading.Thread(target=self.run, daemon=True).start()

    def send_udp(self, dst_mac, src_ip, dst_ip, sport, dport, payload, ttl=255):
        udp = struct.pack("!HHHH", sport, dport, 8 + len(payload), 0) + payload
        pseudo = socket.inet_aton(src_ip) + socket.inet_aton(dst_ip) + struct.pack("!BBH", 0, 17, len(udp))
        c = checksum16(pseudo + udp) or 0xFFFF
        udp = udp[:6] + struct.pack("!H", c) + udp[8:]
        ip = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(udp), 0, 0x4000, ttl, 17, 0, socket.inet_aton(src_ip), socket.inet_aton(dst_ip))
        ip = ip[:10] + struct.pack("!H", checksum16(ip)) + ip[12:]
        frame = dst_mac + FAKE_MAC + b"\x08\x00" + ip + udp
        self.sock.sendto(frame, ("127.0.0.1", self.qemu_port))

    def run(self):
        while not self.stop:
            try:
                self.sock.settimeout(0.5)
                frame, _ = self.sock.recvfrom(65536)
            except socket.timeout:
                continue
            except OSError:
                return
            if len(frame) < 42 or frame[12:14] != b"\x08\x00":
                continue
            ip = frame[14:]
            ihl = (ip[0] & 15) * 4
            if ip[9] != 17:
                self.other += 1
                continue
            src, dst, ttl = socket.inet_ntoa(ip[12:16]), socket.inet_ntoa(ip[16:20]), ip[8]
            sport, dport = struct.unpack("!HH", ip[ihl:ihl + 4])
            payload = ip[ihl + 8:]
            if dport != 5353:
                continue
            try:
                qs = questions_of(payload)
            except (ValueError, IndexError, struct.error):
                continue
            self.queries.append({"dst_mac": frame[0:6], "dst": dst, "ttl": ttl, "sport": sport, "qs": qs})
            reply = answer([(n, t) for n, t, _ in qs])
            if not reply:
                continue
            src_ip = FAKE["Test NAS"]["ip"]
            # The question that wears the unicast mark is answered to the one that asked
            # alone, the way a machine of the network does (RFC 6762 5.4); the one that
            # does not wear it is answered to the group.
            if sport == 5353 and not any(c & 0x8000 for _, _, c in qs):
                self.send_udp(MDNS_MAC, src_ip, "224.0.0.251", 5353, 5353, reply)
            else:
                self.send_udp(frame[6:12], src_ip, src, 5353, sport, reply, ttl=64)

    def close(self):
        self.stop = True
        self.sock.close()


def mdns_part(qemu):
    lan = FakeLan()
    netdev = f"socket,id=n0,udp=127.0.0.1:{lan.port},localaddr=127.0.0.1:{lan.qemu_port}"
    q = []
    for i, w in enumerate(qemu):
        q.append(netdev if i > 0 and qemu[i - 1] == "-netdev" and w.startswith("user,") else w)
    if q == qemu:
        raise SystemExit("FAIL: no -netdev user in the QEMU command")
    g = Guest(q)
    try:
        g.login(dhcp=False)
        g.run("ifconfig eth0 192.0.2.2/24", "fixed address 192.0.2.2/24", "ifconfig failed")
        text = g.run("cat /proc/bramble/network", "Test NAS", "no servers found", 30)
        want = [
            "Office PC\toffice-pc.local\t192.0.2.11\t445\tsmb:445",
            "Test NAS\ttestnas.local\t192.0.2.10\t445\tsmb:445,nfs:2049",
        ]
        for w in want:
            if w not in text:
                g.fail(f"/proc/bramble/network lacks: {w!r}")
        evidence("mDNS browse via fake LAN: " + " | ".join(want))
        g.run("smbutil lookup testnas.local", "IP address of testnas.local: 192.0.2.10", ".local lookup failed")
        evidence(".local name resolved over multicast")
        bad = [x for x in lan.queries if x["dst"] != "224.0.0.251" or x["dst_mac"] != MDNS_MAC or x["ttl"] != 255]
        if not lan.queries or bad:
            g.fail(f"bad mDNS frames from the guest: {bad[:2]}")
        names = {n.lower() for x in lan.queries for n, _, _ in x["qs"]}
        for svc in ("_smb._tcp.local", "_nfs._tcp.local", "_device-info._tcp.local"):
            if svc not in names:
                g.fail(f"the guest did not browse {svc}")
        evidence(f"{len(lan.queries)} guest queries, all to 224.0.0.251 / 01:00:5e:00:00:fb with TTL 255, source port {lan.queries[0]['sport']}")
        g.finish()
    finally:
        g.close()
        lan.close()


def main():
    qemu = sys.argv[1:]
    if not qemu:
        raise SystemExit("usage: netfs-test.py QEMU-COMMAND...")
    global BIG_DATA
    BIG_DATA = os.urandom(BIG)
    digest = hashlib.sha256(BIG_DATA).hexdigest()
    only = os.environ.get("NETFS_ONLY", "")
    try:
        if only in ("", "smb", "nfs"):
            start_servers()
            with tempfile.NamedTemporaryFile(delete=False) as f:
                f.write(BIG_DATA)
            try:
                docker("cp", f.name, f"{SMB_A}:/srv/private/big.bin")
                docker("exec", SMB_A, "chown", "alice", "/srv/private/big.bin")
                docker("cp", f.name, f"{NFS}:/srv/nfs/pub/big.bin")
                docker("exec", NFS, "chmod", "644", "/srv/nfs/pub/big.bin")
            finally:
                os.unlink(f.name)
            pcap = os.environ.get("NETFS_PCAP")
            g = Guest(qemu + (["-object", f"filter-dump,id=d0,netdev=n0,file={pcap}"] if pcap else []))
            try:
                g.login()
                if only in ("", "smb"):
                    smb_part(g, digest)
                else:
                    g.run("printf 'bobpassword1\\nbobpassword1\\n' | adduser bob", "uid 1000", "adduser failed")
                if only in ("", "nfs"):
                    nfs_part(g, digest)
                g.finish()
            finally:
                g.close()
        if only in ("", "mdns"):
            mdns_part(qemu)
    finally:
        if only in ("", "smb", "nfs"):
            stop_servers()
    print("\nnetfs test: all passed")


if __name__ == "__main__":
    main()
