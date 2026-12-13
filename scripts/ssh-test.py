#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


class Drain:
    def __init__(self, g):
        self.g, self.stop = g, False
        self.t = threading.Thread(target=self.loop, daemon=True)
        self.t.start()

    def loop(self):
        while not self.stop and self.g.read(0.1):
            pass

    def end(self):
        self.stop = True
        self.t.join(5)


def ready(port, seconds=60):
    end = time.time() + seconds
    while time.time() < end:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
                s.settimeout(5)
                if s.recv(8).startswith(b"SSH-"):
                    return True
        except OSError:
            pass
        time.sleep(0.5)
    return False


def ssh(port, key, askpass, args, stdin=None, tty=False, password=False, seconds=120):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60"]
    if password:
        cmd += ["-o", "PreferredAuthentications=password", "-o", "PubkeyAuthentication=no", "-o", "NumberOfPasswordPrompts=1"]
    else:
        cmd += ["-i", key, "-o", "IdentitiesOnly=yes", "-o", "PreferredAuthentications=publickey", "-o", "BatchMode=yes"]
    if tty:
        cmd.append("-tt")
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    env.update(SSH_ASKPASS=askpass, SSH_ASKPASS_REQUIRE="force", DISPLAY="none")
    try:
        return subprocess.run(cmd + ["root@127.0.0.1"] + args, input=stdin, capture_output=True, timeout=seconds, env=env)
    except subprocess.TimeoutExpired:
        fail(f"ssh {' '.join(args)} did not finish within {seconds} s")


def typed(port, key, steps):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-i", key, "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-tt", "root@127.0.0.1"]
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env)
    got = bytearray()
    reader = threading.Thread(target=lambda: [got.extend(c) for c in iter(lambda: os.read(p.stdout.fileno(), 4096), b"")], daemon=True)
    reader.start()
    for want, send in steps:
        end = time.time() + 30
        while want and want not in got and time.time() < end and p.poll() is None:
            time.sleep(0.05)
        if want and want not in got:
            p.kill()
            fail(f"the pty session never showed {want!r}: {bytes(got)!r}")
        if not want:
            time.sleep(0.5)
        if send:
            p.stdin.write(send)
            p.stdin.flush()
    try:
        status = p.wait(30)
    except subprocess.TimeoutExpired:
        p.kill()
        fail(f"the pty session did not end after exit: {bytes(got)!r}")
    reader.join(5)
    if status != 0:
        fail(f"the pty session ended with {status}: {bytes(got)!r}")
    return bytes(got).decode(errors="replace")


def main():
    apps_dir, cpio, usr, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    if not shutil.which("ssh") or not shutil.which("ssh-keygen"):
        fail("ssh and ssh-keygen are needed on this machine")
    for app in ("dropbear.app", "dropbearkey.app", "dbclient.app"):
        if not os.path.isfile(os.path.join(apps_dir, app)):
            fail(f"{app} is missing; run make dropbear")
    work = tempfile.mkdtemp(prefix="bramble-ssh-")
    key = os.path.join(work, "id")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "bramble-test", "-f", key], check=True)
    public = open(key + ".pub").read().strip()
    askpass, wrong = os.path.join(work, "askpass"), os.path.join(work, "wrong")
    for path, word in ((askpass, "root"), (wrong, "not-the-password")):
        with open(path, "w") as f:
            f.write(f"#!/bin/sh\necho {word}\n")
        os.chmod(path, 0o700)
    port = at.free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{port}-:22" if a.startswith("user,id=n0") else a for a in qemu]
    extra = [f"system={os.environ['SYSTEM_DIR']}", f"daemons={os.environ['DAEMONS_DIR']}"]
    at.make_initrd(apps_dir, cpio, extra)
    if not os.path.isfile(os.path.join(usr, "bin", "zsh")):
        fail(f"{usr}/bin/zsh is missing; run make zsh")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"apps={cpio}.d", f"usr=@{usr}", *extra], check=True)
    g = at.Guest(qemu)
    results = []
    try:
        if not g.wait(rb"bramble login: ", 120, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 20, 0):
            fail("root could not log in over serial")
        g.check("mkdir -p /root/.ssh; chmod 700 /root/.ssh", [], 0)
        g.check(f"echo '{public}' > /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys", [], 0)
        g.check("dropbearkey.app -t ed25519 -f /root/key-check", ["Public key portion is:", "ssh-ed25519 "], 0)
        g.check("sshd", ["sshd is not running"], 3)
        g.check("sshd start", ["sshd started on port 22"], 0)
        g.check("sshd start", ["sshd is already running (port 22, pid"], 1)
        g.check("sshd status", ["sshd is running (port 22, pid"], 0)
        drain = Drain(g)
        t = time.time()
        r = ssh(port, key, askpass, ["echo", "remote-$USER"], password=True, seconds=300)
        if b"remote-root" not in r.stdout or r.returncode != 0:
            fail(f"password login failed ({r.returncode}): {r.stdout!r} {r.stderr!r}")
        results.append(f"password login and a command ({time.time() - t:.1f} s with key generation)")
        t = time.time()
        r = ssh(port, key, askpass, ["uname -a"])
        if b"Bramble" not in r.stdout or r.returncode != 0:
            fail(f"key login failed ({r.returncode}): {r.stdout!r} {r.stderr!r}")
        results.append(f"key login ({time.time() - t:.2f} s)")
        r = ssh(port, key, askpass, ["echo shell-$ZSH_VERSION; if [ -n \"$HOME\" ]; then for w in a b; do printf %s $w; done; echo; fi"])
        if b"shell-5.9.2" not in r.stdout or b"ab" not in r.stdout.split() or r.returncode != 0:
            fail(f"ssh commands do not run in zsh ({r.returncode}): {r.stdout!r} {r.stderr!r}")
        results.append("commands run in the login shell, zsh")
        r = ssh(port, key, askpass, ["cat /no/such/file"])
        if r.returncode == 0 or b"no/such/file" not in r.stdout + r.stderr:
            fail(f"a failing command gave {r.returncode}: {r.stdout!r} {r.stderr!r}")
        results.append(f"exit status {r.returncode} from a failing command")
        t = time.time()
        r = ssh(port, key, askpass, ["seq 1 20000"])
        lines = r.stdout.split()
        if r.returncode != 0 or len(lines) != 20000 or lines[-1] != b"20000":
            fail(f"seq 1 20000 gave {len(lines)} lines, ended with {lines[-1:]!r}, status {r.returncode}")
        results.append(f"{len(r.stdout)} bytes of output ({time.time() - t:.2f} s)")
        r = ssh(port, key, wrong, ["echo", "x"], password=True)
        if r.returncode != 255:
            fail(f"a wrong password was accepted ({r.returncode})")
        results.append("wrong password refused")
        text = typed(port, key, [(b"root@bramble ~ # ", b"echo pty-$USER-$0\r"), (b"pty-root--zsh", b"\r"), (b"pty-root", b"sleep 30\r"), (b"sleep 30", None), (None, b"\x03"), (None, b"echo after-$USER\r"), (b"after-root", b"exit\r")])
        results.append("interactive pty session in a login zsh with Ctrl-C")
        long = threading.Thread(target=lambda: results.append(("long", ssh(port, key, askpass, ["sleep 4; echo long-done"]))))
        long.start()
        time.sleep(1.5)
        t = time.time()
        r = ssh(port, key, askpass, ["echo", "second-$USER"])
        quick = time.time() - t
        long.join(60)
        done = [x for x in results if isinstance(x, tuple)]
        results[:] = [x for x in results if not isinstance(x, tuple)]
        if b"second-root" not in r.stdout or not done or b"long-done" not in done[0][1].stdout:
            fail(f"two sessions at once failed: {r.stdout!r} {done!r}")
        if quick > 2.5:
            fail(f"a second session waited {quick:.1f} s for the first")
        results.append(f"second session while the first runs ({quick:.2f} s)")
        drain.end()
        g.check("echo console-ok", ["console-ok"], 0)
        start = len(g.out)
        g.send("sleep 3; echo slept\r")
        r = ssh(port, key, askpass, ["echo", "during-$USER"])
        if b"during-root" not in r.stdout:
            fail(f"ssh did not work while the console ran a command: {r.stdout!r}")
        if not g.wait(rb"slept\r\n", 10, start) or not g.wait(re.escape(at.PROMPT), 10, start):
            fail("the console command did not finish")
        results.append("ssh while the console runs a command")
        g.check("grep -c 'Pubkey auth succeeded' /var/log/system.log", [], 0)
        g.check("log show --process com.bramble.sshd", ["com.bramble.sshd["], 0)
        g.check("sshd stop", ["sshd stopped"], 0)
        g.check("sshd status", ["sshd is not running"], 3)
        r = ssh(port, key, askpass, ["echo", "x"], seconds=30)
        if r.returncode != 255:
            fail("ssh still connected after sshd stop")
        g.check("sshd enable", ["sshd will start at boot on port 22", "sshd started on port 22"], 0)
        g.check("cat /root/.dropbear/port; ls -l /root/.dropbear/port", ["22", "-rw-------"], 0)
        g.check("launchctl print-disabled system", ['"com.bramble.sshd" => enabled'], 0)
        g.check("launchctl print system/com.bramble.sshd", ["state = running", "program = /System/Library/CoreServices/sshd.app"], 0)
        r = ssh(port, key, askpass, ["echo", "enabled-$USER"])
        if b"enabled-root" not in r.stdout:
            fail(f"ssh failed after sshd enable: {r.stdout!r}")
        g.check("sshd disable; sshd stop", ["sshd will not start at boot"], 0)
        end = time.time() + 15
        while "sshd is not running" not in g.run("sshd status", 30)[0]:
            if time.time() > end:
                fail("sshd did not stop")
            time.sleep(0.5)
        g.check("launchctl print-disabled system", ['"com.bramble.sshd" => disabled'], 0)
        g.check("ls /root/.dropbear", ["dropbear_ed25519_host_key"], 0)
        results.append("sshd start, status, stop, enable and disable")
        print("\nssh: " + ", ".join(results))
        return 0
    finally:
        g.close()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
