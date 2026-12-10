#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


at = load("apps_test", "apps-test.py")
st = load("ssh_test", "ssh-test.py")
lt = load("launchd_test", "launchd-test.py")

PASSWORD = "Launchd-ssh-9"
LOG = "/System/Library/CoreServices/log.app"
AGENTS = {
    "test.sshagent": dict(ProgramArguments=[LOG, "stream", "--process", "sshagent-quiet"], RunAtLoad=True),
    "test.guiagent": dict(ProgramArguments=[LOG, "stream", "--process", "guiagent-quiet"], RunAtLoad=True, LimitLoadToSessionType="Aqua"),
}
fail = lt.fail


def ssh_cmd(port, askpass, tty):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60"]
    cmd += ["-o", "PreferredAuthentications=password", "-o", "PubkeyAuthentication=no", "-o", "NumberOfPasswordPrompts=1"]
    if tty:
        cmd.append("-tt")
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    env.update(SSH_ASKPASS=askpass, SSH_ASKPASS_REQUIRE="force", DISPLAY="none")
    return cmd + ["alice@127.0.0.1"], env


def session(port, askpass, steps):
    cmd, env = ssh_cmd(port, askpass, True)
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env)
    got = bytearray()
    reader = threading.Thread(target=lambda: [got.extend(c) for c in iter(lambda: os.read(p.stdout.fileno(), 4096), b"")], daemon=True)
    reader.start()
    for want, send, seconds in steps:
        end = time.time() + seconds
        while want and want not in got and time.time() < end and p.poll() is None:
            time.sleep(0.05)
        if want and want not in got:
            p.kill()
            fail(f"the ssh session never showed {want!r}: {bytes(got)!r}")
        if send:
            p.stdin.write(send)
            p.stdin.flush()
    try:
        status = p.wait(30)
    except subprocess.TimeoutExpired:
        p.kill()
        fail(f"the ssh session did not end after exit: {bytes(got)!r}")
    reader.join(5)
    if status != 0:
        fail(f"the ssh session ended with {status}: {bytes(got)!r}")
    return bytes(got).decode(errors="replace")


def main():
    apps_dir, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    if not shutil.which("ssh"):
        fail("ssh is needed on this machine")
    for app in ("dropbear.app", "dropbearkey.app"):
        if not os.path.isfile(os.path.join(apps_dir, app)):
            fail(f"{app} is missing; run make dropbear")
    work = tempfile.mkdtemp(prefix="bramble-launchd-ssh-")
    askpass = os.path.join(work, "askpass")
    with open(askpass, "w") as f:
        f.write(f"#!/bin/sh\necho {PASSWORD}\n")
    os.chmod(askpass, 0o700)
    share = os.path.join(work, "usr", "share", "launchd-ssh")
    os.makedirs(share)
    for label, keys in AGENTS.items():
        with open(os.path.join(share, label + ".plist"), "w") as f:
            f.write(lt.plist(label, keys))
    port = at.free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{port}-:22" if a.startswith("user,id=n0") else a for a in qemu]
    at.make_initrd(apps_dir, cpio, [f"system={os.environ['SYSTEM_DIR']}", f"daemons={os.environ['DAEMONS_DIR']}", f"usr=@{os.path.join(work, 'usr')}"])
    g = at.Guest(qemu)
    results = []
    began = time.time()
    try:
        if not g.wait(rb"bramble login: ", 120, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 20, 0):
            fail("root could not log in over serial")
        g.send("adduser alice\r")
        for prompt in (b"Password for alice: ", b"Type it again: "):
            if not g.wait(re.escape(prompt), 10, len(g.out) - 100):
                fail(f"adduser did not ask {prompt!r}")
            g.send(PASSWORD + "\r")
            time.sleep(0.3)
        if not g.wait(re.escape(at.PROMPT), 10, len(g.out) - 100):
            fail("adduser did not finish")
        uid = lt.number(g.check("sudo -u alice id -u", [], 0))
        if uid <= 0:
            fail("alice has no uid")
        g.check("sudo -u alice mkdir -p /home/alice/Library/LaunchAgents", [], 0)
        g.check("sudo -u alice cp /usr/share/launchd-ssh/test.sshagent.plist /usr/share/launchd-ssh/test.guiagent.plist /home/alice/Library/LaunchAgents/", [], 0)
        g.check(f"launchctl print gui/{uid}", ["logged in = false"], 0)
        g.check("sshd start", ["sshd started on port 22"], 0)
        drain = st.Drain(g)
        t = time.time()
        text = session(port, askpass, [
            (b"alice@bramble", f"sleep 1; launchctl print gui/{uid} | grep -e logged -e desktop\r".encode(), 300),
            (b"on the desktop = false", f"launchctl print gui/{uid}/test.sshagent | grep state\r".encode(), 30),
            (b"state = running", f"launchctl print gui/{uid}/test.guiagent | grep state\r".encode(), 30),
            (b"waiting for a desktop login", b"exit\r", 30),
        ])
        if "logged in = true" not in text:
            fail(f"launchd did not see the ssh login: {text!r}")
        results.append(f"an ssh-only login loads alice's agents and runs the non-GUI one; the GUI one waits for a desktop login ({time.time() - t:.1f} s with host key generation)")
        drain.end()
        lt.until(g, f"launchctl print gui/{uid}/test.sshagent", lambda t: "Could not find service" in t, 15, "the agent was not stopped after the ssh logout")
        g.check("grep 'alice logged in over ssh' /var/log/system.log", [f"user alice logged in over ssh; loading agents in gui/{uid}"], 0)
        g.check("grep 'wait(s) for a desktop login' /var/log/system.log", ["1 wait(s) for a desktop login: test.guiagent"], 0)
        g.check(f"grep 'user {uid} logged out' /var/log/system.log", [f"user {uid} logged out; stopping 2 agent(s) in gui/{uid}"], 0)
        g.check(f"launchctl print gui/{uid}", ["logged in = false"], 0)
        results.append("logging out of ssh stops and unloads them")
        drain = st.Drain(g)
        cmd, env = ssh_cmd(port, askpass, False)
        r = subprocess.run(cmd + ["sleep 1; launchctl list"], capture_output=True, timeout=120, env=env)
        drain.end()
        if r.returncode != 0 or not re.search(rb"\d+\t-?\d+\ttest\.sshagent", r.stdout):
            fail(f"an ssh command did not see its running agent ({r.returncode}): {r.stdout!r} {r.stderr!r}")
        if re.search(rb"\d+\t-?\d+\ttest\.guiagent", r.stdout):
            fail(f"the GUI agent ran for an ssh command: {r.stdout!r}")
        lt.until(g, f"grep -c 'user {uid} logged out' /var/log/system.log", lambda t: lt.number(t) >= 2, 15, "the ssh command's session did not end")
        results.append("an ssh command is a login of its own")
        g.check("sshd stop", ["sshd stopped"], 0)
        print(f"\nlaunchd over ssh: {len(results)} checks in {time.time() - began:.0f} s: " + "; ".join(results))
        return 0
    finally:
        g.close()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
