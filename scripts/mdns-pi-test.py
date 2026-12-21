#!/usr/bin/env python3
"""The name service on aarch64: the calls into the kernel have other numbers there.

Boots the test kernel of the chosen board with a boot archive that carries the name
service and its service record, gives the node an address, and shows three things:
the service stands (its own status, read over the serial line), the name it holds
comes on the wire with the address as its value, and one asking of the name is
answered. All of it runs on an aarch64 kernel, through that kernel's own sockets.
"""
import argparse
import importlib.util
import os
import select
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SPEC = importlib.util.spec_from_file_location("mdns_test", os.path.join(HERE, "mdns-test.py"))
M = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(M)

GROUP, PORT, GUEST, PEER, NET = M.GROUP, M.PORT, M.GUEST, M.PEER, M.NET
A, IN, QU = M.A, M.IN, M.QU


class Guest:
    def __init__(self, cmd, log):
        self.log = log
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.out = b""
        self.deadline = time.time() + 600

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 4096)
                if not chunk:
                    break
                self.out += chunk
                self.log.write(chunk)
                self.log.flush()
        return until is not None and until.encode() in self.out[since:]

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=30):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            raise SystemExit(f"FAIL: {why}")
        found = self.out.index(expect.encode(), start) + len(expect)
        if not self.pump("# ", seconds, found):
            raise SystemExit(f"FAIL: no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def login(self):
        if not self.pump("login:", 180):
            raise SystemExit("FAIL: no login prompt in the time allowed")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password:", 20):
            raise SystemExit("FAIL: no password prompt")
        self.write("root\r")
        if not self.pump("# ", 20):
            raise SystemExit("FAIL: no shell prompt after the login")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()
        self.log.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--cpio", required=True)
    ap.add_argument("--machine", default="raspi3b", choices=["raspi3b", "virt"])
    ap.add_argument("--keep-log", default=None)
    args = ap.parse_args()
    if not os.path.exists(args.kernel) or not os.path.exists(args.cpio):
        raise SystemExit(f"FAIL: no kernel or cpio at {args.kernel} / {args.cpio}")
    if args.keep_log is None:
        args.keep_log = os.path.join(HERE, "..", "build", args.machine, "mdns-pi-test.log")
    os.makedirs(os.path.dirname(os.path.abspath(args.keep_log)), exist_ok=True)

    log = open(args.keep_log, "wb")
    frames = open(args.keep_log + ".frames", "wb")
    lan = M.Lan(frames)
    M._lan = lan

    extra = []
    if args.machine == "virt":
        cmd = ["qemu-system-aarch64", "-M", "virt", "-smp", "2", "-m", "1024",
               "-display", "none", "-serial", "stdio"]
        addr = "0x58000000"
        netdev = (f"-netdev", f"socket,id=n0,connect=127.0.0.1:{lan.port}",
                  "-device", "virtio-net-device,netdev=n0")
    else:
        # the RPi3's on-board network controller is the usb-net device, not a virtio bus
        cmd = ["qemu-system-aarch64", "-M", "raspi3b", "-smp", "4", "-m", "1024",
               "-display", "none", "-serial", "stdio",
               "-device", "usb-kbd", "-device", "usb-mouse"]
        addr = "0x20000000"
        netdev = (f"-netdev", f"socket,id=n0,connect=127.0.0.1:{lan.port}",
                  "-device", "usb-net,netdev=n0")
    cmd += list(netdev) + [
        "-kernel", args.kernel,
        "-device", f"loader,file={args.cpio},addr={addr},force-raw=on",
    ]

    g = Guest(cmd, log)
    rows = []

    def check(ok, what, why):
        rows.append((ok, what, why))
        print(("PASS " if ok else "FAIL ") + what, flush=True)

    try:
        g.login()
        check(True, "the machine answers at its login", "")

        # The address comes in, the way it would on the wire; the service is already
        # standing from the boot, and this is what it takes for its own.
        g.run(f"ifconfig eth0 {NET}2/24", f"{NET}2", "the address would not be taken")

        # The asking before the using: the name is proposed, with the proposal in the
        # place of the authority, before it is held.
        fp = lan.wait_for(M.is_probe, 120)
        check(fp is not None, "the name is asked on the wire before it is held",
              "no asking of the name in the time allowed")

        # The holding: the name comes on the wire with the address as its value, the mark
        # of the unique one, the ordinary life.
        since = 0
        _, rec = M._replies(lan, since, "bramble.local", A, ttl_min=1, unique=True, seconds=120)
        check(rec is not None, "the name is on the wire with the address of the node",
              "no telling of the name in the time allowed")
        check(rec is not None and rec[4] == GUEST,
              "the value the name holds is the address the node took",
              f"the value is {rec[4] if rec is not None else None}, not {GUEST}")

        # The status the service keeps of itself, read the way a user reads it: the
        # command asks the service manager for the process and prints what the service
        # claims.
        out = g.run("mdnsd status", "name service", "the status would not be read")
        check("running (pid" in out, "the name service stands, and says so",
              "the service does not say it runs")
        check("bramble.local" in out, "the status names the name the service holds",
              "the status does not name the held name")
        check(f"{NET}2" in out, "the status shows the address the node stands on",
              "the status does not show the address")

        # One asking of the name, by one on the wire, is answered: the answer is a set
        # of records, on the group, with the flags the format gives.
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, M.mquery("bramble.local", A))
        f, rec = M._replies(lan, since, "bramble.local", A, ttl_min=1, seconds=30)
        check(rec is not None, "one asking of the name is answered on the wire",
              "the asking of the name was not answered")
        if rec is not None:
            p = M.mdns_from(f, "response")
            check(p is not None and p["flags"] == (0x8000 | 0x0400),
                  "the answer carries the flags the format gives, and nothing else",
                  f"the flags are {p['flags']:#06x}" if p is not None else "no packet")
            check(rec[4] == GUEST,
                  "the answer holds the name with the address of the node",
                  f"the value is {rec[4]}, not {GUEST}")
    finally:
        g.close()
        lan.close()
        frames.close()

    bad = [w for ok, w, _ in rows if not ok]
    print(f"\n{len(rows) - len(bad)}/{len(rows)} passed", flush=True)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
