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
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


at = load("apps_test", "apps-test.py")
st = load("ssh_test", "ssh-test.py")

APPS = ["cconc", "dropbear", "dropbearkey", "tmux", "awk", "timeout"]
TMUX = "tmux -S /tmp/conc-tmux"
AWK_RUNS = 20


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def timed(g, command, seconds=30):
    t = time.time()
    text, status = g.run(command, seconds)
    return text, status, time.time() - t


def sessions(g, results):
    text, status, _ = timed(g, "cconc.app group", 300)
    if status != 0 or "cconc group: all ok" not in text:
        fail(f"two shells on ptys in one group: {text.strip()!r}")
    results.append("two pty shells in one group: " + ", ".join(re.findall(r"\(worst \d+ ms\)", text)))
    text, status, _ = timed(g, "cconc.app split", 30)
    if status != 0:
        fail(f"cconc split did not start its sessions ({status}): {text!r}")
    end = time.time() + 300
    worst = 0.0
    while True:
        text, _, took = timed(g, "cat /tmp/cconc.out", 30)
        worst = max(worst, took)
        if "cconc split:" in text:
            break
        if time.time() > end:
            fail(f"cconc split did not finish: {text!r}")
        time.sleep(1)
    if "cconc split: all ok" not in text:
        fail(f"two shells on ptys as separate services: {text.strip()!r}")
    if worst > 2.0:
        fail(f"the console took {worst:.1f} s to answer while the pty sessions ran")
    results.append("two pty shells as separate services: " + ", ".join(re.findall(r"\(worst \d+ ms\)", text)) + f", console worst {worst:.2f} s")


def remote(g, results, port, key, askpass):
    g.check("mkdir -p /root/.ssh; chmod 700 /root/.ssh", [], 0)
    public = open(key + ".pub").read().strip()
    g.check(f"echo '{public}' > /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys", [], 0)
    g.check("sshd start", ["sshd started on port 22"], 0)
    drain = st.Drain(g)
    r = st.ssh(port, key, askpass, ["echo", "ready-$USER"], password=True, seconds=300)
    drain.end()
    if b"ready-root" not in r.stdout:
        fail(f"ssh did not log in: {r.stdout!r} {r.stderr!r}")
    g.check(f"{TMUX} new-session -d -s w", [], 0, 30)
    g.check(f"{TMUX} send-keys -t w 'sleep 10; echo tmux-slept > /tmp/tmux-slept' Enter", [], 0, 30)
    long = []
    worker = threading.Thread(target=lambda: long.append(st.ssh(port, key, askpass, ["sleep 10; echo ssh-slept"], seconds=60)))
    worker.start()
    time.sleep(1.5)
    _, status, took = timed(g, "echo console-ok", 10)
    if status != 0 or took > 1.0:
        fail(f"the console took {took:.1f} s to run echo while ssh and tmux ran sleep")
    checks = [f"echo {took:.2f} s"]
    text, status, took = timed(g, f"{TMUX} list-panes -t w | wc -l", 15)
    if status != 0 or "1" not in text or took > 3.0:
        fail(f"tmux list-panes at the console gave {status} in {took:.1f} s: {text!r}")
    checks.append(f"tmux list-panes {took:.2f} s")
    _, status, took = timed(g, "sshd status", 10)
    if status != 0 or took > 1.0:
        fail(f"sshd status at the console gave {status} in {took:.1f} s")
    checks.append(f"sshd status {took:.2f} s")
    start = len(g.out)
    g.send("sleep 3; echo console-slept\r")
    time.sleep(0.5)
    drain = st.Drain(g)
    t = time.time()
    r = st.ssh(port, key, askpass, ["echo", "during-$USER"], seconds=30)
    quick = time.time() - t
    drain.end()
    if b"during-root" not in r.stdout or quick > 2.5:
        fail(f"a second ssh session took {quick:.1f} s while the console slept: {r.stdout!r}")
    checks.append(f"second ssh {quick:.2f} s")
    if not g.wait(rb"console-slept\r\n", 10, start) or not g.wait(re.escape(at.PROMPT), 10, start):
        fail("the console sleep did not finish")
    drain = st.Drain(g)
    worker.join(60)
    drain.end()
    if not long or b"ssh-slept" not in long[0].stdout:
        fail(f"the long ssh command did not finish: {long!r}")
    end = time.time() + 20
    while "tmux-slept" not in g.run("cat /tmp/tmux-slept 2>/dev/null", 10)[0]:
        if time.time() > end:
            fail("the tmux pane did not finish its sleep")
        time.sleep(0.5)
    g.check(f"{TMUX} kill-server", [], 0, 30)
    g.check("sshd stop", ["sshd stopped"], 0, 30)
    results.append("console while ssh and tmux run sleep: " + ", ".join(checks))


def preemption(g, results):
    worst = 0.0
    for i in range(AWK_RUNS):
        _, status, took = timed(g, "timeout 2 awk 'BEGIN { while (1) x++ }'", 30)
        if status != 124:
            fail(f"timeout 2 awk run {i + 1} ended with {status} after {took:.1f} s")
        worst = max(worst, took)
    if worst > 6.0:
        fail(f"timeout 2 awk took up to {worst:.1f} s")
    results.append(f"timeout 2 awk busy loop {AWK_RUNS} times (worst {worst:.1f} s)")


def main():
    apps_dir, ports_usr, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    if not shutil.which("ssh") or not shutil.which("ssh-keygen"):
        fail("ssh and ssh-keygen are needed on this machine")
    missing = [a for a in APPS if not os.path.isfile(os.path.join(apps_dir, f"{a}.app"))]
    if missing:
        fail(f"missing {', '.join(a + '.app' for a in missing)}")
    work = tempfile.mkdtemp(prefix="bramble-conc-")
    key = os.path.join(work, "id")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "bramble-test", "-f", key], check=True)
    askpass = os.path.join(work, "askpass")
    with open(askpass, "w") as f:
        f.write("#!/bin/sh\necho root\n")
    os.chmod(askpass, 0o700)
    port = at.free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{port}-:22" if a.startswith("user,id=n0") else a for a in qemu]
    apps = [f"apps/{a}.app={os.path.join(apps_dir, a + '.app')}" for a in APPS]
    extra = [f"system={os.environ['SYSTEM_DIR']}", f"daemons={os.environ['DAEMONS_DIR']}"]
    usr = os.path.join(work, "usr")
    shutil.copytree(ports_usr, usr, symlinks=True, ignore=lambda d, names: [n for n in names if n == "zsh" and os.path.basename(d) == "bin"])
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio] + apps + [f"usr=@{usr}"] + extra, check=True)
    g = at.Guest(qemu)
    results = []
    try:
        if not g.wait(rb"bramble login: ", 180, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 30, 0):
            fail("root could not log in over serial")
        sessions(g, results)
        remote(g, results, port, key, askpass)
        preemption(g, results)
    finally:
        g.close()
        shutil.rmtree(work, ignore_errors=True)
    print("\nconc: " + "; ".join(results))
    print("\nPASS: shells, ssh, tmux and the console run side by side")
    return 0


if __name__ == "__main__":
    sys.exit(main())
