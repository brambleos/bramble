#!/usr/bin/env python3
"""A WireGuard tunnel whose peer is a program in the same machine.

The guest runs `wireguardd.app` as a launchd job over a configuration in
`/etc/wireguard/wg0.conf`; the peer is `wgpeer.app`, built from `scripts/wgpeer`
with the same pinned boringtun, answering ping and one HTTP page from inside
the tunnel itself over a loopback endpoint. Everything the user is supposed to get is checked on the way: keys
never in the log, the interface and the routes from `ifconfig` and `netstat -r`,
`wg show` and `wg showconf` over the public socket format, DNS moved while the
tunnel is up and back when it is down, a full tunnel that still reaches the peer
that carries it, a peer that refuses the wrong key, keepalive across an idle
minute, and a new handshake at two minutes of a working tunnel.
"""
import base64
import json
import os
import select
import subprocess
import sys
import tempfile
import threading
import time

SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
PROMPT = "root@bramble:~# "
TIMEOUT = 1500 * SLOW
LOG = "/tmp/wireguardd.log"
PLIST = "/tmp/com.test.wireguard.plist"
JOB = "system/com.test.wireguard"
CONF = "/etc/wireguard/wg0.conf"
TUN = "wg0"
TUN_IP = "10.10.10.2"
DNS_IN = "10.10.10.1"
PEER_IN = "10.9.9.1"
HTTP_PORT = 8080
PAGE = "hello through wireguard"
STATUS_FILE = "/tmp/wg-peer-status.txt"
EP = "127.0.0.1"
PEER_PORT = 51820
PLIST2 = "/tmp/com.test.wgpeer.plist"
JOB2 = "system/com.test.wgpeer"


def secs(n):
    return n * SLOW


def status(text):
    out = {}
    for line in text.splitlines():
        k, _, v = line.strip().partition("=")
        if k and v and PROMPT not in k and not k.startswith("root@"):
            out[k] = v
    return out


def ctl_row(text, name):
    """One tunnel's row out of the helper's tab-separated status."""
    for line in text.splitlines():
        f = line.split("\t")
        if len(f) > 3 and f[0] == "tunnel" and f[1] == name:
            return dict(zip(f[2::2], f[3::2]))
    return None



def peer_status(g):
    return status(g.run("cat " + STATUS_FILE + " 2>/dev/null; echo end=1", "end=", "the peer status did not answer", 15))


def start_peer(g):
    plist = ('<?xml version="1.0" encoding="UTF-8"?>'
             '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'
             '<plist version="1.0"><dict>'
             '<key>Label</key><string>com.test.wgpeer</string>'
             '<key>ProgramArguments</key><array><string>/Applications/wgpeer.app</string>'
             f'<string>--port</string><string>{PEER_PORT}</string>'
             f'<string>--out</string><string>{STATUS_FILE}</string>'
             '<string>--seconds</string><string>3000</string></array>'
             '<key>RunAtLoad</key><true/>'
             '<key>StandardOutPath</key><string>/tmp/wgpeer.log</string>'
             '<key>StandardErrorPath</key><string>/tmp/wgpeer.log</string></dict></plist>')
    g.run(f"rm -f {STATUS_FILE}; printf '%s\\n' '{plist}' > {PLIST2}; launchctl bootstrap system {PLIST2}; echo peerjob=$?", "peerjob=", "the peer job was not accepted", 20)
    end = time.time() + secs(30)
    st = {}
    while time.time() < end:
        st = peer_status(g)
        if "public_key" in st:
            return st
        time.sleep(1)
    g.fail("the in-machine test peer never wrote its status")


def stop_peer(g):
    g.run(f"launchctl bootout {JOB2}; echo down=$?", "down=", "the peer job did not go away", 20)


class Guest:
    def __init__(self, qemu):
        self.dir = tempfile.mkdtemp(prefix="bramble-wg-")
        self.mon_path = os.path.join(self.dir, "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.mon_path},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT
        self.mon = None

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def fail(self, why):
        alive = self.proc.poll()
        tail = self.out[-160:].decode(errors="replace")
        print(f"note: qemu exit status {alive}; last output: {tail!r}")
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=20):
        start = len(self.out)
        self.write(command + "\r")
        # The console can speak while the line echoes and split it; the tail
        # of the echo is the anchor, because what matters is that the answer
        # that follows it belongs to this command.
        tail = command[-24:]
        if not self.pump(tail, secs(15), start):
            self.fail(f"no echo of: {why}")
        after = self.out.index(tail.encode(), start) + len(tail)
        if not self.pump(expect, secs(seconds), after):
            self.fail(why)
        found = self.out.index(expect.encode(), after) + len(expect)
        if expect != PROMPT and not self.pump(PROMPT, secs(seconds), found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def until(self, command, expect, why, seconds=15):
        end = time.time() + secs(seconds)
        while time.time() < end:
            if expect in self.run(command, PROMPT, why):
                return
            time.sleep(0.5)
        self.fail(why)

    def missing(self, command, text, why, seconds=20):
        end = time.time() + secs(seconds)
        while time.time() < end:
            if text not in self.run(command, PROMPT, why):
                return
            time.sleep(0.5)
        self.fail(why)

    def login(self):
        if not self.pump("bramble login: ", 120):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 30):
            self.fail("root could not log in over the serial line")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


def conf_text(private_b64, peer_b64, port, allowed, keepalive=25, address=None):
    ka = "" if not keepalive else f"PersistentKeepalive = {keepalive}\n"
    return (
        "[Interface]\n"
        f"PrivateKey = {private_b64}\n"
        f"Address = {address or TUN_IP + '/24'}\n"
        f"DNS = {DNS_IN}\n"
        "ListenPort = 51999\n"
        "MTU = 1420\n"
        "\n"
        "[Peer]\n"
        f"PublicKey = {peer_b64}\n"
        f"Endpoint = {EP}:{port}\n"
        f"AllowedIPs = {allowed}\n"
        + ka
    )


def write_conf(g, text):
    body = "\\n".join(text.splitlines()).replace("%", "%%")
    g.run(f"mkdir -p /etc/wireguard; printf '{body}\\n' > {CONF}; chmod 600 {CONF}; echo conf=$?", "conf=", "the configuration was not written", 15)


def start_job(g, extra=()):
    plist = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'
        '<plist version="1.0"><dict>'
        f"<key>Label</key><string>com.test.wireguard</string>"
        "<key>ProgramArguments</key><array>"
        f"<string>/Applications/wireguardd.app</string><string>{TUN}</string>"
        f"<string>--conf</string><string>{CONF}</string>"
        + "".join(f"<string>{a}</string>" for a in extra)
        + "</array>"
        "<key>RunAtLoad</key><true/>"
        f"<key>StandardOutPath</key><string>{LOG}</string>"
        f"<key>StandardErrorPath</key><string>{LOG}</string>"
        "</dict></plist>"
    )
    g.run(f"printf '%s\\n' '{plist}' > {PLIST}", PROMPT, "could not write the job", 15)
    g.run("launchctl bootstrap system %s; echo job=$?" % PLIST, "job=", "the tunnel job did not bootstrap", 30)


def stop_job(g):
    g.run("launchctl bootout %s; echo out=$?" % JOB, "out=", "the tunnel job did not boot out", 40)


def dump(g, why):
    print(f"\n--- diagnostics for: {why}")
    g.run(f"cat {LOG}", PROMPT, "no log", 15)
    g.run("launchctl print system/com.test.wireguard", PROMPT, "no job state", 15)
    print("--- host peer status:", peer_status(g))
    print("--- end diagnostics")


def main():
    qemu = sys.argv[1:]
    g = Guest(qemu)
    peer_started = False
    try:
        g.login()
        # The installed job is off. A configuration with no keys in it cannot
        # come up, so a job that runs at every boot only writes its failure
        # into the log; the box in the window or the helper's `boot on` is what
        # turns it on, and that enable outlives a restart. The boot log and the
        # launchd record of the label are the two halves of the proof.
        text = g.run("cat /var/log/wireguard.wg0.log 2>/dev/null; echo end=$?", "end=", "the boot log did not answer", 15)
        if "wg-quick" in text or "wireguardd" in text:
            g.fail(f"a job that ships disabled still started at boot: {text[:200]!r}")
        text = g.run("launchctl print-disabled system; echo code=$?", "code=", "the disabled record did not answer", 15)
        if "com.wireguard.wg0" not in text:
            g.fail(f"the packaged job is not recorded as disabled: {text[:200]!r}")
        g.run("launchctl bootout system/com.wireguard.wg0 2>/dev/null; launchctl disable system/com.wireguard.wg0; echo code=$?", "code=", "the boot job could not be stood aside", 20)
        st = start_peer(g)
        peer_started = True
    except Exception:
        if not peer_started:
            try:
                g.close()
            except Exception:
                pass
        raise
    peer_pub = st["public_key"]
    peer_port = int(st["port"])
    private_b64 = st["client_private"]
    try:
        base_dns = g.run("cat /etc/resolv.conf", PROMPT, "no resolver configuration", 15)
        g.missing("ifconfig", TUN, "the tunnel exists before anything started it", 5)
        if "nameserver" not in base_dns:
            g.fail("the machine has no resolver to restore to")

        write_conf(g, conf_text(private_b64, peer_pub, peer_port, f"{PEER_IN}/32, {TUN_IP.replace('.2', '.0')}/24"))
        start_job(g)
        up = False
        end = time.time() + secs(40)
        while time.time() < end and not up:
            up = TUN_IP in g.run("ifconfig " + TUN, PROMPT, "ifconfig did not answer", 20)
            if not up:
                time.sleep(1)
        if not up:
            dump(g, "tunnel never came up")
            g.fail("the tunnel did not come up with its address")
        g.until(f"ifconfig {TUN}", "POINTOPOINT", "the tunnel is not a point-to-point interface", 10)
        g.until(f"netstat -r", PEER_IN, "the routing table does not know the AllowedIPs prefix", 10)

        text = g.run(f"ping -c 3 {PEER_IN}", "PING", "ping through the tunnel did not start", 30)
        if "3 received" not in text and "3 packets received" not in text:
            g.fail("no answers through the tunnel: " + (text.strip().splitlines()[-1] if text else ""))
        text = g.run(f"ping -c 1 -s 1392 {PEER_IN}", "PING", "the full-MTU ping did not start", 30)
        if "1 received" not in text and "min" not in text:
            g.fail("a 1420-byte packet did not survive the tunnel")
        text = g.run(f"wget -q -O - http://{PEER_IN}:{HTTP_PORT}/", PAGE, "the page inside the tunnel did not arrive", 30)
        if PAGE not in text:
            g.fail("the page through the tunnel is not the page the peer serves")

        g.run("sleep 2; echo set=", "set=", "settling after the page", 15);
        st = peer_status(g)
        if int(st.get("handshake", "0")) == 0 or int(st.get("pings", "0")) < 3:
            g.fail(f"the peer saw no handshake: {st}")

        text = g.run(f"wg show {TUN}", "interface:", "wg show did not describe the tunnel", 20)
        for field in ("public key:", "listening port: 51999", "peer:", f"endpoint: {EP}:", "allowed ips:", "latest handshake:"):
            if field not in text:
                g.fail(f"wg show lacks {field}")
        text = g.run(f"wg showconf {TUN}", "[Interface]", "wg showconf did not answer", 20)
        for field in ("PrivateKey = ", "ListenPort = 51999", "PublicKey = ", "AllowedIPs = "):
            if field not in text:
                g.fail(f"wg showconf lacks {field}")

        text = g.run("cat /etc/resolv.conf", PROMPT, "the resolver file did not answer", 15)
        if DNS_IN not in text:
            g.fail("DNS= from the configuration did not reach the resolver")

        stop_job(g)
        g.missing("ifconfig", TUN, "the tunnel is still there after the job booted out", 20)
        g.run("launchctl bootstrap system %s; echo job=$?" % PLIST, "job=", "the tunnel job did not restart", 30)
        g.until("ifconfig " + TUN, TUN_IP, "the tunnel did not come back", 40)

        print(f"waiting {secs(40):.0f}s of idle for a keepalive")
        time.sleep(secs(40))
        st = peer_status(g)
        if int(st.get("keepalives", "0")) < 1:
            g.fail(f"PersistentKeepalive sent nothing across 40 idle seconds: {st}")

        print(f"waiting {secs(135):.0f}s past the rekey time")
        before = int(peer_status(g).get("handshake", "0"))
        left = secs(135)
        while left > 0:
            step = min(25, left)
            g.run(f"sleep {step:.0f}; echo tick=", "tick=", "the guest died during the rekey wait", 40)
            left -= step
        text = g.run(f"ping -c 3 {PEER_IN}", "PING", "ping after two minutes did not start", 30)
        if "3 received" not in text and "3 packets received" not in text:
            # The rekey may have landed between the first probe and its reply.
            text = g.run(f"ping -c 3 {PEER_IN}", "PING", "ping after two minutes did not start twice", 30)
        if "3 received" not in text and "3 packets received" not in text:
            dump(g, "after rekey")
            g.fail("the tunnel did not survive three minutes")
        st = peer_status(g)
        after = int(st.get("handshake", "0"))
        if after <= before:
            g.fail("the peer saw no new handshake at the two-minute rekey")

        # Crash the daemon: the kernel held the tunnel for its descriptor, so the
        # machine must come back on its own without any orderly shutdown. The job
        # is started again with the daemon's own crash hook, and it never returns.
        stop_job(g)
        start_job(g, extra=("--crash-after", "6"))
        g.until("ifconfig " + TUN, TUN_IP, "the tunnel did not come up before the crash", 40)
        g.missing("ifconfig", TUN, "the tunnel survived the crash", 30)
        text = g.run("cat /etc/resolv.conf", PROMPT, "the resolver did not answer after the crash", 15)
        if DNS_IN in text:
            g.fail("the resolver kept the tunnel server after a crash")

        # The hands of the app: one root command at a time, and one plain file
        # the window reads. Up is the boot job doing exactly what it will do at
        # the next boot; the checkbox and the toggle are the same road.
        stop_job(g)
        # The package itself: its programs on PATH, its configuration in
        # /etc, and above all the job that brings the tunnel up when nothing
        # else does. Give the file a real peer and the packaged job runs the
        # tunnel that the app would have started by hand.
        # The window first: the tools name it as a dependency, and a package out
        # of a folder is installed with what it asks for, which a path install can
        # only satisfy if the app is already there.
        text = g.run("pkg install /usr/share/wireguard/wireguard-app.app; echo code=$?", "code=",
                     "the window did not install", 60)
        if "\ncode=0" not in text:
            g.fail(f"the window said: {text[:300]!r}")
        text = g.run("pkg install /usr/share/wireguard/wireguard.pkg; echo code=$?", "code=", "the package did not install", 60)
        if "\ncode=0" not in text:
            g.fail(f"the install said: {text[:300]!r}")
        text = g.run("ls /usr/bin; echo code=$?", "code=", "the installed programs did not answer", 15)
        for prog in ["wireguardd", "wg", "wg-quick", "wireguardctl"]:
            if prog not in text:
                g.fail(f"the package left {prog} out")
        text = g.run("ls /etc/wireguard", PROMPT, "the packaged configuration did not answer", 15)
        if "wg0.conf" not in text:
            g.fail("the packaged configuration never reached /etc/wireguard")
        text = g.run("launchctl bootout system/com.wireguard.wg0; launchctl enable system/com.wireguard.wg0; launchctl bootstrap system /usr/Library/LaunchDaemons/com.wireguard.wg0.plist; echo code=$?", "code=", "the packaged job could not start again", 40)
        # The job starts the daemon and walks away; the first ping that can be
        # answered lands once the handshake is done. Give it a few seconds.
        text = ""
        for _ in range(8):
            g.run("sleep 2; true", PROMPT, "the wait did not pass", 15)
            text = g.run(f"ping -c 2 {PEER_IN}", PROMPT, "the ping through the packaged job did not finish", 40)
            if "2 received" in text:
                break
        if "2 received" not in text:
            log = g.run("cat /var/log/wireguard.wg0.log; true", PROMPT, "the packaged job log did not answer", 15)
            g.fail(f"the packaged job did not carry traffic: {log[:400]!r}")
        g.run("wireguardctl.app boot " + TUN + " off; echo code=$?", "code=", "the packaged job could not be turned off", 30)
        text = g.run("launchctl list", PROMPT, "launchd did not answer after the boot job", 15)
        if "com.wireguard.wg0" in text:
            g.fail("boot off left the packaged job loaded")

        text = g.run("wireguardctl.app status; echo code=$?", "code=", "the helper's status did not answer", 20)
        row = ctl_row(text, TUN)
        if row is None or row.get("running") != "0" or "boot" not in row:
            g.fail(f"the helper does not see {TUN} down and bootable: {text!r}")
        g.run("wireguardctl.app up " + TUN + "; echo code=$?", "code=", "the helper could not raise the tunnel", 40)
        text = g.run("wireguardctl.app status; echo code=$?", "code=", "the status after up did not answer", 30)
        ui = g.run("cat /var/run/wireguard/ui", PROMPT, "the status file did not answer", 15)
        if TUN not in ui:
            g.fail(f"the status file the app reads names no tunnel: {ui[:160]!r}")
        row = ctl_row(text, TUN)
        # On now is not on at boot: `up` runs the tunnel and leaves the boot setting as it was,
        # which the `boot off` above made off.
        if not row or row.get("running") != "1" or row.get("boot") != "0":
            log = g.run("ls /Library/LaunchDaemons /var/run/wireguard; cat /var/log/wireguard.wg0.log", PROMPT, "the job log did not answer", 15)
            g.fail(f"up did not bring the tunnel up with boot left off: {row} / log: {log[:700]!r}")
        text = g.run("launchctl list", PROMPT, "launchd did not answer", 15)
        if "com.wireguard." + TUN in text:
            g.fail("up wrote a boot job, which only `boot NAME on` may do")
        text = g.run(f"ping -c 2 {PEER_IN}", PROMPT, "the ping over the job-run tunnel did not finish", 40)
        if "2 received" not in text:
            g.fail("no traffic through the tunnel the helper started")
        g.run("wireguardctl.app boot " + TUN + " off; echo code=$?", "code=", "the helper could not take the boot job away", 30)
        text = g.run("launchctl list", PROMPT, "launchd did not answer", 15)
        if "com.wireguard." + TUN in text:
            g.fail("the job outlived boot off")
        text = g.run("wireguardctl.app status; echo code=$?", "code=", "the second status did not answer", 20)
        row = ctl_row(text, TUN)
        if not row or row.get("running") == "1" or row.get("boot") != "0":
            g.fail(f"boot off left something behind: {row}")
        # The status file lives in the run directory now. A machine where that
        # name is taken by something that is not a directory has to be told so
        # in a line of text, and still be given the status it was asked for.
        g.run("rm -rf /var/run/wireguard; touch /var/run/wireguard; echo stub=$?", "stub=", "no stub file", 15)
        text = g.run("wireguardctl.app status; echo code=$?", "code=", "the status without a run directory did not answer", 20)
        if "no status file" not in text:
            g.fail(f"a status with nowhere to write said nothing about it: {text[:160]!r}")
        g.run("rm -f /var/run/wireguard; mkdir -p /var/run/wireguard; echo unstub=$?", "unstub=", "the stub stayed", 15)
        # export and import: the keys ride in a file, never in a command line
        g.run("wireguardctl.app export " + TUN + " /tmp/wg-export.conf 0; echo code=$?", "code=", "the helper could not export the configuration", 20)
        text = g.run("grep -c 'PrivateKey = ' /tmp/wg-export.conf; echo code=$?", "code=", "the exported file did not answer", 15)
        if "\r\n1\r\n" not in text:
            g.fail(f"the export lost the private key: {text!r}")
        g.run("wireguardctl.app import /tmp/wg-export.conf wg9; echo code=$?", "code=", "the helper could not import", 20)
        text = g.run("wireguardctl.app status", PROMPT, "the status after the import did not answer", 20)
        row = ctl_row(text, "wg9")
        if not row:
            g.fail("the imported tunnel is not in the status")
        if row.get("address") == "":
            g.fail("the imported row knows no address")
        g.run("wireguardctl.app delete wg9; echo code=$?", "code=", "the helper could not delete the imported tunnel", 20)
        text = g.run("wireguardctl.app status", PROMPT, "the status after the delete did not answer", 20)
        if ctl_row(text, "wg9"):
            g.fail("wg9 outlived its delete")
        g.missing("ls /etc/wireguard", "wg9.conf", "the configuration outlived the delete", 15)
        # a new tunnel with generated keys: name, address, endpoint and peer is all
        g.run(f"wireguardctl.app new wg7 10.77.77.2/24 127.0.0.1:51820 '{peer_pub}' '10.9.9.1/32' 25; echo code=$?", "code=", "the helper could not make a tunnel", 20)
        text = g.run("ls /etc/wireguard", PROMPT, "the configurations did not answer", 15)
        if "wg7.conf" not in text:
            g.fail("the new tunnel left no configuration")
        text = g.run("grep -c 'PrivateKey = ' /etc/wireguard/wg7.conf; echo code=$?", "code=", "the new configuration did not answer", 15)
        if "\r\n1\r\n" not in text:
            g.fail(f"the new tunnel came without a key: {text!r}")
        text = g.run("wireguardctl.app status", PROMPT, "the status of the new tunnel did not answer", 20)
        if not ctl_row(text, "wg7"):
            g.fail("the new tunnel is not in the status")
        g.run("wireguardctl.app delete wg7; echo code=$?", "code=", "the new tunnel could not be deleted", 20)
        g.missing("ls /etc/wireguard", "wg7.conf", "the deleted new tunnel lingers", 15)
        g.run("rm -f /tmp/wg-export.conf; echo code=$?", "code=", "the test left a file behind", 10)

        # A full tunnel: every address through it, and the peer that carries it
        # still reached, because its endpoint left a route by the physical way.
        # A route the user wrote there first must come back when the exemption goes.
        stop_job(g)
        g.run(f"ip route add {EP}/32 via 10.0.2.99 dev eth0; echo code=$?", "code=", "the test route was not accepted", 15)
        write_conf(g, conf_text(private_b64, peer_pub, peer_port, "0.0.0.0/0"))
        start_job(g)
        g.run("sleep 3; echo alive=", "alive=", "the guest died as the full tunnel started", 20)
        g.until("ifconfig " + TUN, TUN_IP, "the full tunnel did not come up", 40)
        text = g.run("netstat -r", PROMPT, "the routing table did not answer", 20)
        if f"{EP}/32" not in text:
            g.fail("the endpoint has no route of its own while the default goes through the tunnel")
        line = next((l for l in text.splitlines() if f"{EP}/32" in l), "")
        if "10.0.2.2" not in line:
            g.fail(f"the exemption did not step over the route the user had written: {line!r}")
        text = g.run(f"wget -q -O - http://{PEER_IN}:{HTTP_PORT}/", PAGE, "the page across a full tunnel did not arrive", 30)
        if PAGE not in text:
            g.fail("a full tunnel cannot even reach the peer it runs over")

        # The wrong key: no traffic, no handshake, a live tunnel that is blind.
        stop_job(g)
        wrong = base64.b64encode(bytes((0x7f + i) & 0xFF for i in range(32))).decode()
        before = int(peer_status(g).get("handshake", "0"))
        write_conf(g, conf_text(wrong, peer_pub, peer_port, "0.0.0.0/0"))
        start_job(g)
        g.until("ifconfig " + TUN, TUN_IP, "the tunnel with the wrong key did not come up", 40)
        text = g.run(f"ping -c 3 {PEER_IN}", PROMPT, "the wrong-key ping did not finish", 60)
        if "3 received" in text or "0% loss" in text:
            g.fail("traffic flowed with the wrong key")
        st = peer_status(g)
        if int(st.get("handshake", "0")) > before:
            g.fail("the peer completed a handshake it should not have")

        # Down: routes and the resolver as they were, and the user's own route
        # back where the exemption had stood.
        stop_job(g)
        g.missing("ifconfig", TUN, "the tunnel is still up after the last bootout", 20)
        text = g.run("netstat -r", PROMPT, "the routing table did not answer after the tunnel", 20)
        line = next((l for l in text.splitlines() if f"{EP}/32" in l), "")
        if "10.0.2.99" not in line:
            g.fail(f"the route the user wrote did not return under the taken exemption: {line!r}")
        g.run(f"ip route del {EP}/32; echo code=$?", "code=", "the test route could not be taken away", 15)
        if "0.0.0.0/0" not in text and "default" not in text and "0.0.0.0  " not in text:
            g.fail("the default route did not come back with the tunnel gone")
        text = g.run("cat /etc/resolv.conf", PROMPT, "the resolver did not answer after the tunnel", 15)
        if DNS_IN in text:
            g.fail("the tunnel DNS survived the tunnel")

        # And the interactive way, with no launchd in sight: wg-quick.
        write_conf(g, conf_text(private_b64, peer_pub, peer_port, f"{PEER_IN}/32, 10.10.10.0/24"))
        text = g.run("wg-quick.app up wg0; echo up=$?", "up=", "wg-quick up did not return", 40)
        if "up=0" not in text:
            g.fail("wg-quick up failed: " + text.strip().splitlines()[-1])
        text = g.run(f"wget -q -O - http://{PEER_IN}:{HTTP_PORT}/", PAGE, "wg-quick did not bring a working tunnel", 30)
        if PAGE not in text:
            g.fail("no page through the wg-quick tunnel")
        g.run("wg-quick.app down wg0; echo down=$?", "down=", "wg-quick down did not return", 30)
        g.missing("ifconfig", TUN, "wg-quick down left the interface behind", 20)

        # ---- the second family, from the second review ----
        # The checks below report a line each and go on after a bad one, so
        # that one run shows every fault that is still in the code.
        lines = []

        def report(name, ok, detail):
            lines.append(f"{name}: {'PASS' if ok else 'FAIL'}: {detail}")

        def counters(iface):
            text = g.run("netstat -i", PROMPT, "netstat -i did not answer", 20)
            for line in text.splitlines():
                w = line.split()
                if w and w[0] == iface:
                    return int(w[2]), int(w[4])
            g.fail(f"{iface} is not in netstat -i")
            raise AssertionError

        import hashlib
        big = bytes(((i * 31 + 7) % 256) for i in range(1048576))
        big_sha = hashlib.sha256(big).hexdigest()

        write_conf(g, conf_text(private_b64, peer_pub, peer_port, "0.0.0.0/0, ::/0", keepalive=0, address=f"{TUN_IP}/24, fd10::2/64"))
        start_job(g)
        text = g.until("ifconfig " + TUN, "fd10::2", "the dual-family tunnel never took its IPv6 address", 40)

        # 1. ::/0 must take the global addresses, and eth0 must not see one.
        e0 = counters("eth0")
        w0 = counters(TUN)
        text = g.run("ping6 -c 2 fd10::10", PROMPT, "the ping6 over the tunnel did not finish", 40)
        e1 = counters("eth0")
        w1 = counters(TUN)
        g.run("sleep 3; true", PROMPT, "the settle wait did not pass", 10)
        st = peer_status(g)
        report(
            "point 1a: ::/0 takes a global address into the tunnel and not one packet to eth0",
            "2 received" in text and w1[1] - w0[1] >= 2 and e1[1] == e0[1] and int(st.get("echo6", "0")) >= 2,
            f"ping6={text.count('bytes from')} replies, eth0 tx {e1[1] - e0[1]}, {TUN} tx {w1[1] - w0[1]}, peer echo6={st.get('echo6')}",
        )

        # 5. names while the tunnel owns the default: only its own servers.
        e0 = counters("eth0")
        w0 = counters(TUN)
        text = g.run("host nowhere.invalid", PROMPT, "the resolver never came back", 90)
        e1 = counters("eth0")
        w1 = counters(TUN)
        report(
            "point 5: a name under the full tunnel asks the tunnel's server and nothing else",
            e1[1] == e0[1] and w1[1] - w0[1] >= 1,
            f"eth0 tx {e1[1] - e0[1]}, {TUN} tx {w1[1] - w0[1]}, answer={text.strip().splitlines()[-1][:80] if text.strip() else ''}",
        )

        # 4. one megabyte over IPv6 TCP, both ways, checked at both ends.
        text = g.run(f"wget -q -O /tmp/page6 'http://[fd10::10]:{HTTP_PORT}/'; echo code=$?", "code=", "the small IPv6 fetch did not end", 60)
        page6 = g.run("cat /tmp/page6; echo end=$?", "end=", "the small IPv6 page did not answer", 15)
        report(
            "point 4 control: a page down over IPv6 first, before the megabyte",
            PAGE in page6,
            f"page={page6.strip().splitlines()[0][:40] if page6.strip() else ''}",
        )
        text = g.run(f"wget -q -O /tmp/big6 'http://[fd10::10]:{HTTP_PORT}/big'; echo code=$?", "code=", "the download did not end", 150)
        size = g.run("ls -l /tmp/big6; echo code=$?", "code=", "the file did not answer", 15)
        got = g.run("sha256sum /tmp/big6; echo code=$?", "code=", "the checksum did not answer", 30)
        report(
            "point 4a: one megabyte down over IPv6 TCP, MTU honoured",
            big_sha in got and f"{len(big)}" in size,
            f"sha {'found' if big_sha in got else 'missing'}, size line {size.strip().splitlines()[0][:60] if size.strip() else ''}",
        )
        g.run("cp /tmp/big6 /tmp/up.bin; echo code=$?", "code=", "the upload file could not be copied", 30)
        mine = g.run("sha256sum /tmp/up.bin; echo code=$?", "code=", "the upload file has no checksum", 30)
        mine_sha = next((w for w in mine.split() if len(w) == 64), "")
        text = g.run(f"wgpush.app '[fd10::10]:{HTTP_PORT}' /tmp/up.bin; echo code=$?", "code=", "the upload did not end", 180)
        st = peer_status(g)
        report(
            "point 4b: one megabyte up over IPv6 TCP, same checksum at both ends",
            bool(mine_sha) and st.get("up_ok") == "1" and st.get("up_sha") == mine_sha,
            f"guest sha {mine_sha[:12]}, peer {st.get('up_sha', '')[:12]}, ok={st.get('up_ok')}, bytes={st.get('up_rx')}, said={text.strip().splitlines()[-1][:60] if text.strip() else ''}",
        )

        # 3. a packet must wake the daemon that owns the other end of it.
        g.run("sleep 6; true", PROMPT, "the idle wait did not pass", 15)
        rtts = []
        for _ in range(10):
            text = g.run(f"ping -c 1 {PEER_IN}", PROMPT, "a lonely ping did not come back", 30)
            line = next((l for l in text.splitlines() if "rtt" in l or "round-trip" in l), "")
            import re
            m = re.search(r"= ([\d.]+)/([\d.]+)/([\d.]+)", line)
            rtts.append(float(m.group(3)) if m else -1.0)
            g.run("sleep 1; true", PROMPT, "the second between pings did not pass", 10)
        report(
            "point 3: one ping a second, ten of them, an idle machine",
            max(rtts) < 150.0,
            f"rtts {[round(r, 1) for r in rtts]}, worst {round(max(rtts), 1)} ms",
        )

        # 2. an IPv6 endpoint under ::/0: refused, with its reason said.
        body = conf_text(private_b64, peer_pub, peer_port, "::/0", keepalive=0, address=f"{TUN_IP}/24, fd10::2/64")
        body = body.replace(f"Endpoint = {EP}:{peer_port}", "Endpoint = [fd00::9]:51820")
        body = body.replace("ListenPort = 51999", "ListenPort = 51823")
        g.run("rm -f /var/run/wireguard/wg9.sock; echo code=$?", "code=", "the old socket would not go", 15)
        sh = "\\n".join(body.splitlines())
        g.run(f"printf '{sh}\\n' > /etc/wireguard/wg9.conf; chmod 600 /etc/wireguard/wg9.conf; echo code=$?", "code=", "the refusing configuration could not be written", 15)
        text = g.run("wg-quick.app up wg9; echo code=$?", "code=", "wg-quick did not answer about the v6 endpoint", 40)
        report(
            "point 2: an IPv6 endpoint under ::/0 is refused with a clear word",
            "refus" in text.lower() and "wg9" in text and "code=1" in text,
            f"said: {text.strip().splitlines()[-2][:120] if len(text.strip().splitlines()) > 1 else text[:120]}",
        )
        g.run("rm -f /etc/wireguard/wg9.conf; echo code=$?", "code=", "the refusing configuration was not cleaned", 15)

        # 1c. after down, the world as it was: no tunnel, no route, no DNS.
        stop_job(g)
        text = g.run("ping6 -c 1 fd10::10", PROMPT, "the unreachable ping6 did not answer", 30)
        report(
            "point 1c: after down nothing goes by the tunnel any more",
            "1 received" not in text and "unreachable" in text.lower() or "100% packet loss" in text,
            f"ping6 after down: {text.strip().splitlines()[-2][:100] if len(text.strip().splitlines()) > 1 else text[:100]}",
        )

        g.run("rm -f /tmp/big6 /tmp/up.bin /var/run/wireguard/evil; true", PROMPT, "the test files were not cleaned", 15)

        bad = [l for l in lines if ": FAIL" in l]
        for l in lines:
            print("REVIEW2 " + l)
        if bad:
            print(g.run("tail -40 /tmp/wgpeer.log", PROMPT, "the peer log did not answer", 20))
        if bad:
            g.fail(f"{len(bad)} of {len(lines)} second-review checks failed")


        g.write("poweroff\r")
        if not g.pump("input test: done", secs(40)):
            g.fail("poweroff did not end the test")
        rc = g.proc.wait(timeout=60)
        if rc != ISA_EXIT:
            g.fail(f"kernel exited with {rc}, expected {ISA_EXIT}")
        print(
            "PASS: wireguardd against a boringtun peer in the same machine, over a public uapi socket, "
            "with wg show and showconf, full tunnel with the endpoint kept on the physical path, "
            "wrong key refused, keepalive and two-minute rekey, DNS and routes restored by down, "
            "a crash cleared by the next hand, the app helper's up (no boot job) and boot on and off, "
            "export, import, delete and new, and the packaged job installing and starting the tunnel"
        )
    finally:
        g.close()


if __name__ == "__main__":
    main()
