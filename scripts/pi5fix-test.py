#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
LABEL = "PI5FIX"
START = 2048
SECTORS = 131072
WIDTH, HEIGHT = 1280, 720
STAMP = re.compile(r"^\[ *\d+\.\d{6}\] ")


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


at = load("apps_test", "apps-test.py")
st = load("ssh_test", "ssh-test.py")


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def stick(path):
    path = os.path.abspath(path)
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(SECTORS * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", LABEL, "-S", "512", "-s", str(SECTORS), part], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        with open(part, "rb") as p:
            f.write(p.read())
    os.remove(part)
    return path


def script(path, *words):
    count = path + ".n"
    lines = ["#!/bin/sh", f"n=$(cat {count} 2>/dev/null || echo 0)", f"echo $((n + 1)) > {count}", "case $n in"]
    for i, w in enumerate(words):
        lines.append(f"  {i}) printf '%s\\n' '{w}' ;;" if i < len(words) - 1 else f"  *) printf '%s\\n' '{w}' ;;")
    lines.append("esac")
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\n")
    os.chmod(path, 0o700)
    return path


def password(port, askpass, prompts=1, seconds=120):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60",
           "-o", "PreferredAuthentications=password", "-o", "PubkeyAuthentication=no", "-o", f"NumberOfPasswordPrompts={prompts}", "root@127.0.0.1", "echo", "in-$USER"]
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    env.update(SSH_ASKPASS=askpass, SSH_ASKPASS_REQUIRE="force", DISPLAY="none")
    try:
        return subprocess.run(cmd, capture_output=True, timeout=seconds, env=env)
    except subprocess.TimeoutExpired:
        fail(f"a password login did not finish within {seconds} s")


def keyed(port, key, command, stdin=b"", seconds=60):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60",
           "-i", key, "-o", "IdentitiesOnly=yes", "-o", "PreferredAuthentications=publickey", "-o", "BatchMode=yes", "root@127.0.0.1", command]
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    try:
        return subprocess.run(cmd, input=stdin, capture_output=True, timeout=seconds, env=env)
    except subprocess.TimeoutExpired:
        fail(f"ssh '{command}' did not finish within {seconds} s")


def stdin_cases(port, key, right, work):
    results = []
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR",
           "-i", key, "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "root@127.0.0.1", "uname", "-a"]
    t = time.time()
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    try:
        out, _ = p.communicate(timeout=20)
    except subprocess.TimeoutExpired:
        p.kill()
        fail("ssh HOST uname -a waited for its input to close")
    if b"Bramble" not in out:
        fail(f"ssh HOST uname -a with its input open printed {out!r}")
    results.append(f"ssh HOST uname -a ends with its input left open ({time.time() - t:.2f} s)")
    r = keyed(port, key, "rm -rf stdin-test; mkdir -p stdin-test/d; cd stdin-test; mkdir -p d; cat >> f", b"x\n")
    if r.returncode != 0:
        fail(f"echo x | ssh 'mkdir -p d; cat >> f' failed ({r.returncode}): {r.stderr!r}")
    r = keyed(port, key, "cat stdin-test/f")
    if r.stdout != b"x\n":
        fail(f"echo x | ssh 'mkdir -p d; cat >> f' left {r.stdout!r} in f")
    r = keyed(port, key, "printf 'a\\nb\\n' > stdin-test/g; true; uname >/dev/null; sort -r | head -n 1", b"one\ntwo\nthree\n")
    if r.stdout != b"two\n":
        fail(f"built-ins before a reader took its input: {r.stdout!r}")
    results.append("echo x | ssh HOST 'mkdir -p d; cat >> f' leaves x in f, and built-ins that do not read leave the input to the next command")
    if not os.path.exists("/usr/bin/ssh-copy-id"):
        results.append("no /usr/bin/ssh-copy-id on this machine, so it was not tried")
        return results
    second = os.path.join(work, "second")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "bramble-copied", "-f", second], check=True)
    copy = ["/usr/bin/ssh-copy-id", "-i", second + ".pub", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "PubkeyAuthentication=no", "root@127.0.0.1"]
    r = subprocess.run(copy, capture_output=True, timeout=120, env=dict(env, SSH_ASKPASS=right, SSH_ASKPASS_REQUIRE="force", DISPLAY="none"), stdin=subprocess.DEVNULL)
    if r.returncode != 0 or not re.search(rb"Number of key\(s\) added:\s+1\b", r.stdout + r.stderr):
        fail(f"ssh-copy-id failed ({r.returncode}): {r.stdout!r} {r.stderr!r}")
    r = keyed(port, second, "echo copied-$USER")
    if b"copied-root" not in r.stdout:
        fail(f"ssh-copy-id said the key was added, but it does not log in ({r.returncode}): {r.stderr!r}")
    r = keyed(port, key, "cat /root/.ssh/authorized_keys")
    keys = [l for l in r.stdout.decode(errors="replace").splitlines() if l.strip()]
    if len(keys) != 2 or not keys[0].endswith("bramble-test") or not keys[1].endswith("bramble-copied"):
        fail(f"authorized_keys after ssh-copy-id: {r.stdout!r}")
    results.append("the Mac's ssh-copy-id (default mode, with a password) adds a key that then logs in, after the one already there")
    return results


def at_once(*jobs):
    out = [None] * len(jobs)
    threads = [threading.Thread(target=lambda i=i, j=j: out.__setitem__(i, j())) for i, j in enumerate(jobs)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(300)
    return out


def monitor(g):
    for _ in range(50):
        try:
            m = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            m.connect(g.sock)
            return m
        except OSError:
            time.sleep(0.1)
    fail("no QEMU monitor")


def say(mon, g, line, wait=0.2):
    mon.sendall(line.encode() + b"\n")
    end = time.time() + wait
    while time.time() < end:
        g.read(0.02)


def login(g):
    if not g.wait(rb"bramble login: ", 180, 0):
        fail("no login prompt")
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(re.escape(at.PROMPT), 20, 0):
        fail("root could not log in over serial")


def until(g, command, ok, seconds, why):
    end = time.time() + seconds
    while True:
        text, _ = g.run(command, 30)
        if ok(text):
            return text
        if time.time() > end:
            fail(f"{why}: {text!r}")
        time.sleep(0.5)


def ssh_part(apps_dir, cpio, usr, qemu):
    if not shutil.which("ssh") or not shutil.which("ssh-keygen") or not shutil.which("newfs_msdos"):
        fail("ssh, ssh-keygen and newfs_msdos are needed on this machine")
    work = tempfile.mkdtemp(prefix="bramble-pi5fix-")
    key = os.path.join(work, "id")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "bramble-test", "-f", key], check=True)
    public = open(key + ".pub").read().strip()
    right = script(os.path.join(work, "right"), "root")
    wrong = script(os.path.join(work, "wrong"), "not-the-password")
    empty = script(os.path.join(work, "empty"), "")
    image = stick(os.path.join(work, "stick.img"))
    port = at.free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{port}-:22" if a.startswith("user,id=n0") else a for a in qemu]
    extra = [f"system={os.environ['SYSTEM_DIR']}", f"daemons={os.environ['DAEMONS_DIR']}"]
    at.make_initrd(apps_dir, cpio, extra)
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"apps={cpio}.d", f"usr=@{usr}", *extra], check=True)
    usb = ["-drive", f"if=none,id=s,format=raw,file={image}", "-device", "usb-storage,drive=s,id=s,bus=usb-bus.0,port=3,removable=on"]
    g = at.Guest(qemu + usb)
    results = []
    try:
        if not g.wait(rf"on /Volumes/{LABEL}\r?\n".encode(), 180, 0):
            fail("the stick was not mounted at boot")
        login(g)
        mon = monitor(g)
        text, _ = g.run("dmesg", 30)
        lines = [l for l in text.replace("\r", "").split("\n") if l.strip()]
        if not lines or not all(STAMP.match(l) for l in lines):
            bad = next((l for l in lines if not STAMP.match(l)), None)
            fail(f"dmesg lines have no timestamps: {bad!r}")
        if not any(re.search(r"usb0-3: connected \(\w+, portsc [0-9a-f]{8}\)", l) for l in lines):
            fail("dmesg does not log the stick's connection with its port state")
        g.check("echo pi5fix-$USER", ["pi5fix-root"], 0)
        g.check("dmesg | grep -c pi5fix-root", ["0"], 1)
        results.append(f"dmesg has {len(lines)} timestamped kernel lines, the connect line with portsc, and none of the console session")

        g.check("mkdir -p /root/.ssh; chmod 700 /root/.ssh", [], 0)
        g.check(f"echo '{public}' > /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys", [], 0)
        for i in range(3):
            g.check("sshd start", ["sshd started on port 22"], 0, 300)
            drain = st.Drain(g)
            t = time.time()
            r = st.ssh(port, key, right, ["echo", f"cycle-{i}"], seconds=60)
            drain.end()
            if f"cycle-{i}".encode() not in r.stdout:
                fail(f"ssh right after 'sshd start' (round {i + 1}) failed ({r.returncode}): {r.stdout!r} {r.stderr!r}")
            results.append(f"round {i + 1}: ssh straight after 'sshd start' logged in ({time.time() - t:.2f} s)")
            if i < 2:
                g.check("sshd stop", ["sshd stopped"], 0)
        drain = st.Drain(g)
        r = password(port, wrong)
        if r.returncode != 255:
            fail(f"a wrong password was accepted ({r.returncode})")
        t = time.time()
        r = password(port, right)
        if b"in-root" not in r.stdout:
            fail(f"the right password straight after a wrong one was refused ({r.returncode}): {r.stderr!r}")
        results.append(f"right password straight after a wrong one: in ({time.time() - t:.2f} s)")
        for f in os.listdir(work):
            if f.endswith(".n"):
                os.remove(os.path.join(work, f))
        retry = script(os.path.join(work, "retry"), "not-the-password", "root")
        t = time.time()
        r = password(port, retry, prompts=3)
        if b"in-root" not in r.stdout:
            fail(f"the right password on the second prompt of one connection was refused ({r.returncode}): {r.stderr!r}")
        results.append(f"wrong then right in one connection: in after the delay ({time.time() - t:.2f} s)")
        a, b = at_once(lambda: password(port, wrong), lambda: password(port, right))
        if a.returncode != 255 or b"in-root" not in b.stdout:
            fail(f"two clients at once, one wrong: {a.returncode} {b.returncode} {b.stderr!r}")
        a, b = at_once(lambda: password(port, right), lambda: password(port, right))
        if b"in-root" not in a.stdout or b"in-root" not in b.stdout:
            fail(f"two clients at once with the right password: {a.returncode} {b.returncode} {a.stderr!r} {b.stderr!r}")
        results.append("two clients at once: a wrong password does not lock out a right one, and two right ones both get in")
        for _ in range(4):
            password(port, wrong)
        r = password(port, right)
        if b"in-root" not in r.stdout:
            fail(f"the right password after four wrong ones was refused ({r.returncode}): {r.stderr!r}")
        r = password(port, empty)
        if r.returncode != 255:
            fail(f"an empty password was accepted ({r.returncode})")
        drain.end()
        until(g, "grep -c 'Empty password attempt' /var/log/system.log", lambda t: t.strip().isdigit() and int(t.strip()) >= 1, 10, "the empty password was not logged as empty")
        results.append("the right password after four wrong ones gets in; an empty password is refused and logged as empty")
        drain = st.Drain(g)
        results += stdin_cases(port, key, right, work)
        drain.end()

        g.check("echo hello > /Volumes/PI5FIX/note.txt; cat /Volumes/PI5FIX/note.txt", ["hello"], 0)
        mark = len(g.out)
        say(mon, g, "device_del s")
        for want, why in ((rb"usb0-3: connection dropped, nothing answers on the port \(unplugged or switched off\) \(\w+, portsc [0-9a-f]{8}\)", "the unplug was not logged with the port state"),
                          (rb"usb0-3: 46f4:0001 disconnected", "the unplug was not noticed"),
                          (rf"mount: /Volumes/{LABEL} removed without being ejected".encode(), "the volume was not dropped")):
            if not g.wait(want, 20, mark):
                fail(why)
        text, _ = g.run("ls /Volumes; mount", 30)
        if LABEL in text:
            fail(f"/Volumes/{LABEL} is still there after the unplug: {text!r}")
        g.check(f"cat /Volumes/{LABEL}/note.txt", [], 1)
        results.append("unplugging the mounted stick logs the port state and leaves nothing mounted")
        text = until(g, "grep 'kernel\\[0\\]' /var/log/system.log | grep 'usb0-3: connection dropped'", lambda t: "connection dropped" in t, 10, "the unplug did not reach the system log")
        if not re.search(r"kernel\[0\]: \[ *\d+\.\d{6}\] usb0-3: connection dropped", text):
            fail(f"the unplug line in the system log has no kernel timestamp: {text!r}")
        until(g, "grep -c 'removed without being ejected' /var/log/system.log", lambda t: t.strip().isdigit() and int(t.strip()) >= 1, 10, "the unejected volume did not reach the system log")
        mark = len(g.out)
        say(mon, g, f"drive_add 0 if=none,id=s2,format=raw,file={image}")
        say(mon, g, "device_add usb-storage,drive=s2,id=s2,bus=usb-bus.0,port=3,removable=on")
        if not g.wait(rb"usb0-3: connected \(\w+, portsc [0-9a-f]{8}\)", 20, mark) or not g.wait(rf"on /Volumes/{LABEL}\r?\n".encode(), 30, mark):
            fail("the stick did not come back after a re-plug")
        g.check(f"cat /Volumes/{LABEL}/note.txt", ["hello"], 0)
        results.append("runtime kernel lines reach /var/log/system.log with kernel timestamps; a re-plug mounts the stick again")
        g.check("sshd stop", ["sshd stopped"], 0)
        mon.close()
    finally:
        g.close()
        shutil.rmtree(work, ignore_errors=True)
    return results


def desktop_part(cpio, system_dir, sysapps_dir, daemons_dir, qemu):
    if not shutil.which("newfs_msdos"):
        fail("newfs_msdos is needed on this machine")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"system={system_dir}", f"sysapps={sysapps_dir}", f"daemons={daemons_dir}"], check=True)
    work = tempfile.mkdtemp(prefix="bramble-pi5fix-")
    image = stick(os.path.join(work, "stick.img"))
    qemu = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}"]
    g = at.Guest(qemu)
    results = []
    try:
        if not g.wait(rb"desktop: \d+x\d+ at scale", 240, 0):
            fail("the window server did not draw the login screen")
        mon = monitor(g)
        login(g)

        def keys(text):
            for c in text:
                say(mon, g, "sendkey " + {"\n": "ret"}.get(c, c), 0.05)

        def shot(name):
            path = os.path.join(work, name + ".ppm")
            if os.path.exists(path):
                os.remove(path)
            say(mon, g, f"screendump {path}", 0.5)
            for _ in range(100):
                if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                    break
                g.read(0.1)
            data = open(path, "rb").read()
            m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
            return int(m[1]), data[m.end():]

        say(mon, g, "mouse_move -3000 -3000", 0.3)
        mark = len(g.out)
        keys("wrong\n")
        if not g.wait(rb"desktop: login failed for root", 30, mark):
            fail("a wrong password was accepted on the desktop")
        t = time.time()
        keys("root\n")
        if not g.wait(rb"desktop: root logged in", 30, mark):
            fail("the right password typed during the delay after a wrong one did not log in")
        took = time.time() - t
        waited = g.wait(rb"desktop: login for root waits \d+ ms after a wrong password", 1, mark)
        results.append(f"desktop: the right password typed straight after a wrong one logged in after the delay ({took:.1f} s{', held while the delay ran' if waited else ''})")
        g.read(3.0)
        mark = len(g.out)
        say(mon, g, f"drive_add 0 if=none,id=s,format=raw,file={image}")
        say(mon, g, "device_add usb-storage,drive=s,id=s")
        if not g.wait(rf"on /Volumes/{LABEL}\r?\n".encode(), 60, mark):
            fail("the plugged-in stick was not mounted")
        g.read(3.0)
        mark = len(g.out)
        say(mon, g, "device_del s")
        if not g.wait(rf"mount: /Volumes/{LABEL} removed without being ejected".encode(), 30, mark):
            fail("the unplugged volume was not dropped")
        if not g.wait(rf"desktop: disk {LABEL} was not ejected properly".encode(), 15, mark):
            fail("the desktop did not tell the user the disk was not ejected properly")
        g.read(1.0)
        w, after = shot("after")
        shown = time.time()
        x0, y0, x1, y1 = WIDTH - 360, 20, WIDTH, 160
        changed = 0
        g.read(7.0)
        while changed < 2000 and time.time() - shown < 40:
            g.read(1.0)
            _, later = shot("later")
            changed = sum(1 for y in range(y0, y1, 2) for x in range(x0, x1, 2) if after[(y * w + x) * 3:(y * w + x) * 3 + 3] != later[(y * w + x) * 3:(y * w + x) * 3 + 3])
        gone = time.time() - shown
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(os.path.join(work, "after.ppm"), os.environ["BRAMBLE_SHOTS"])
            shutil.copy(os.path.join(work, "later.ppm"), os.environ["BRAMBLE_SHOTS"] + ".later.ppm")
        if changed < 2000:
            fail(f"no notification showed at the top right of the screen and went away ({changed} sampled pixels differ)")
        text, _ = g.run("ls /Volumes; mount", 30)
        if LABEL in text:
            fail(f"/Volumes/{LABEL} is still there after the unplug: {text!r}")
        results.append(f"desktop: unplugging a mounted stick shows the not-ejected notification, gone {gone:.0f} s later ({changed} sampled pixels changed), and leaves nothing mounted")
        mon.close()
    finally:
        g.close()
        shutil.rmtree(work, ignore_errors=True)
    return results


def main():
    mode = sys.argv[1]
    if mode == "ssh":
        results = ssh_part(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5:])
    elif mode == "desktop":
        results = desktop_part(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:])
    else:
        fail(f"unknown part {mode}")
    print("\npi5fix: " + "; ".join(results))
    print("\nPASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
