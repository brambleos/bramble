#!/usr/bin/env python3
import hashlib
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("netfs_test", os.path.join(HERE, "netfs-test.py"))
nt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nt)

PORT = int(os.environ.get("NETFS_STALL_PORT", "1447"))
SMB = f"bnfs-stall-{PORT}"
INITRD = "0x58000000"
BIG = 20_000_000
GAP_MAX_MS = 1000
LISTS = 40


def fail(g, why):
    g.fail(why)


def start_server():
    smb = os.path.join(nt.SERVERS, "samba")
    if not nt.docker("images", "-q", nt.SMB_IMAGE).strip():
        nt.docker("build", "-q", "-t", nt.SMB_IMAGE, smb)
    nt.docker("rm", "-f", SMB, check=False)
    nt.docker("run", "-d", "--name", SMB, "-p", f"127.0.0.1:{PORT}:445", "-v", f"{smb}/smb-default.conf:/etc/samba/run.conf:ro", "-v", f"{smb}/start.sh:/start.sh:ro", nt.SMB_IMAGE, "/start.sh")
    nt.listening(SMB, 445)
    data = os.urandom(BIG)
    with tempfile.NamedTemporaryFile(delete=False) as f:
        f.write(data)
    try:
        for name in ("big.bin", "stall-a.bin", "stall-b.bin"):
            nt.docker("cp", f.name, f"{SMB}:/srv/private/{name}")
    finally:
        os.unlink(f.name)
    nt.docker("exec", SMB, "sh", "-c", f"mkdir -p {' '.join(f'/srv/private/lists/d{i}' for i in range(2 * LISTS))} && chown -R alice /srv/private")
    return hashlib.sha256(data).hexdigest()


def number(text, pattern, why, g):
    m = re.search(pattern, text)
    if not m:
        fail(g, why)
    return float(m.group(1))


def stalled(g, command, marker, why):
    start = len(g.out)
    g.write(command + "\r")
    if not g.pump("ticker:", 180, start):
        fail(g, why)
    g.pump("# ", 30, start)
    text = g.out[start:].decode(errors="replace")
    took = number(text, marker + r".* after ([\d.]+) s", f"no result from {command}", g)
    gap = number(text, r"longest gap (\d+) ms", "no ticker result", g)
    trip = number(text, r"longest pipe round trip (\d+) ms", "no round trip result", g)
    ticks = number(text, r"ticker: (\d+) ticks", "no tick count", g)
    return text, took, gap, trip, ticks


def pause(g):
    time.sleep(6)
    nt.docker("pause", SMB)
    nt.evidence(f"{SMB} paused: the server takes the connection but never answers")


def resume(g):
    nt.docker("unpause", SMB)
    t = time.time()
    nt.until_ok(g, "ls /Volumes/private", "big.bin", "the share did not come back", 120)
    nt.evidence(f"server resumed; the share answered again after {time.time() - t:.1f} s")


def main():
    work, qemu = sys.argv[1], sys.argv[2:]
    cpio = os.path.join(work, "netstall.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps/netstall.app={os.path.abspath(os.path.join(work, 'netstall.app'))}"], check=True)
    digest = start_server()
    g = nt.Guest(qemu + ["-device", f"loader,file={cpio},addr={INITRD},force-raw=on"])
    r = {}
    gaps = {}
    wrong = []
    try:
        g.login()
        g.ok(f"mount_smbfs //alice:wonderland@10.0.2.2:{PORT}/private", "mount failed")
        g.run("netstall speed /Volumes/private/big.bin", "speed:", "the speed run did not finish", 600)
        g.pump("# ", 30)
        r["user"] = number(g.out.decode(errors="replace"), r"speed: \d+ bytes in [\d.]+ s, ([\d.]+) MB/s", "the user-space read failed", g)
        t = time.time()
        g.ok("cp /Volumes/private/big.bin /tmp/big.bin", "kernel copy failed", 600)
        r["cp"] = BIG / (time.time() - t) / 1e6
        g.run("sha256sum /tmp/big.bin", digest, "the copied file differs", 120)
        g.ok("rm /tmp/big.bin", "rm failed")
        text, took, gap, trip, _ = stalled(g, "netstall run 'cp /Volumes/private/big.bin /tmp/big.bin'", "stalled command:", "the shell copy never ended")
        if "exit 0" not in text:
            fail(g, "the shell copy in a second shell failed")
        g.run("sha256sum /tmp/big.bin", digest, "the copy from the second shell differs", 120)
        r["shcp"] = BIG / took / 1e6
        gaps["healthy cp in a shell"] = (gap, trip)
        nt.evidence(f"normal copy: user-space read {r['user']:.2f} MB/s, serial shell cp {r['cp']:.2f} MB/s, cp in a second shell {r['shcp']:.2f} MB/s (other process: longest gap {gap:.0f} ms, pipe round trip {trip:.0f} ms), sha256 matches")
        start = len(g.out)
        g.run("netstall ops /Volumes/private", "steps", "the file operations test did not finish", 120)
        g.pump("# ", 30, start)
        wrong = [line.strip() for line in g.out[start:].decode(errors="replace").splitlines() if line.startswith("ops:") and line.endswith("FAILED")]
        listing = nt.docker("exec", SMB, "ls", "/srv/private")
        if "ops-" in listing:
            wrong.append(f"the server still has test files: {listing}")
        nt.evidence("user-space create, O_CREAT|O_EXCL, write, rename, mkdir, rmdir and unlink over the share: " + ("; ".join(wrong) if wrong else "all behave as on a local disk"))
        text = g.run(f"netstall list /Volumes/private/lists {LISTS} /Volumes/private/big.bin", "list:", "the listing test did not finish", 300)
        g.pump("# ", 30)
        text = g.out.decode(errors="replace")
        r["list_alone"] = number(text, r"alone average ([\d.]+) ms", "no listing result", g)
        r["list_busy"] = number(text, r"read loop average ([\d.]+) ms", "no listing result", g)
        r["list_busy_max"] = number(text, r"read loop average [\d.]+ ms longest ([\d.]+) ms", "no listing result", g)
        nt.evidence(f"listing {LISTS} folders: {r['list_alone']:.1f} ms each alone, {r['list_busy']:.1f} ms each (longest {r['list_busy_max']:.1f} ms) while another process reads 20 MB at a time")

        pause(g)
        text, took, gap, trip, ticks = stalled(g, "netstall run 'cat /Volumes/private/stall-b.bin > /dev/null'", "stalled command:", "the stalled cat never ended")
        if "exit 0" in text:
            fail(g, "cat from a silent server did not fail")
        r["cat_s"] = took
        gaps["cat builtin, server paused"] = (gap, trip)
        nt.evidence(f"cat (shell built-in) on a silent server ended with an error after {took:.1f} s; another process ticked {ticks:.0f} times, longest gap {gap:.0f} ms, pipe round trip {trip:.0f} ms")
        resume(g)

        pause(g)
        text, took, gap, trip, ticks = stalled(g, "netstall read /Volumes/private/stall-a.bin", "stalled read:", "the stalled read never ended")
        if "failed" not in text.split("stalled read:", 2)[-1]:
            fail(g, "the read against a silent server did not fail")
        r["read_s"] = took
        gaps["read() syscall, server paused"] = (gap, trip)
        nt.evidence(f"read() on a silent server ended with an error after {took:.1f} s; another process ticked {ticks:.0f} times, longest gap {gap:.0f} ms, pipe round trip {trip:.0f} ms")
        g.run("echo still-here", "\r\nstill-here\r\n", "the shell did not answer after the stall", 10)
        resume(g)
        g.run("netstall speed /Volumes/private/big.bin", "speed:", "the speed run after recovery did not finish", 600)
        g.pump("# ", 30)
        g.ok("umount /Volumes/private", "umount failed")
        if b"panic" in g.out.lower():
            fail(g, "the kernel panicked")
        g.finish()
    finally:
        g.close()
        nt.docker("rm", "-f", SMB, check=False)
    worst = max(max(v) for v in gaps.values())
    if wrong:
        print("FAIL: " + "; ".join(wrong))
        raise SystemExit(1)
    print("\nRESULT " + " ".join(f"{k}={v:.2f}" for k, v in r.items()) + " " + " ".join(f"[{k}: gap {a:.0f} ms, trip {b:.0f} ms]" for k, (a, b) in gaps.items()))
    if worst >= GAP_MAX_MS:
        print(f"FAIL: other processes stalled for {worst:.0f} ms")
        raise SystemExit(1)
    print("netfs stall test: passed")


if __name__ == "__main__":
    main()
