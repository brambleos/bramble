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
WIDTH, HEIGHT = 1280, 720
BACK_WITHIN = 2.0
LABEL = "system/com.bramble.windowserver"


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


at = load("apps_test", "apps-test.py")
st = load("ssh_test", "ssh-test.py")
PROMPT = at.PROMPT


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


class Shell:
    def __init__(self, port, key):
        cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60", "-i", key, "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-tt", "root@127.0.0.1"]
        env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env)
        self.got = bytearray()
        self.reader = threading.Thread(target=lambda: [self.got.extend(c) for c in iter(lambda: os.read(self.p.stdout.fileno(), 4096), b"")], daemon=True)
        self.reader.start()

    def expect(self, want, seconds, why):
        end = time.time() + seconds
        while want not in self.got and time.time() < end and self.p.poll() is None:
            time.sleep(0.05)
        if want not in self.got:
            fail(f"{why}: the ssh session never showed {want!r} (ended: {self.p.poll()}): {bytes(self.got)[-400:]!r}")

    def send(self, text):
        self.p.stdin.write(text)
        self.p.stdin.flush()

    def close(self):
        self.send(b"exit\r")
        try:
            status = self.p.wait(30)
        except subprocess.TimeoutExpired:
            self.p.kill()
            fail("the ssh session did not end after exit")
        if status != 0:
            fail(f"the ssh session ended with {status}")


def make_initrd(cpio, apps_dir, system_dir, sysapps_dir, daemons_dir):
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    for app in ("dropbear.app", "dropbearkey.app"):
        src = os.path.join(apps_dir, app)
        if not os.path.isfile(src):
            fail(f"{app} is missing; run make dropbear")
        shutil.copy(src, stage)
    for need in ("windowserver.app", "launchd.app"):
        if not os.path.isfile(os.path.join(system_dir, need)):
            fail(f"{need} is missing from {system_dir}")
    if not os.path.isfile(os.path.join(daemons_dir, "com.bramble.windowserver.plist")):
        fail("the window server's launch daemon is missing")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"apps={stage}", f"system={system_dir}", f"sysapps={sysapps_dir}", f"daemons={daemons_dir}"], check=True)


def main():
    cpio, apps_dir, system_dir, sysapps_dir, daemons_dir, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:]
    if not shutil.which("ssh") or not shutil.which("ssh-keygen"):
        fail("ssh and ssh-keygen are needed on this machine")
    make_initrd(cpio, apps_dir, system_dir, sysapps_dir, daemons_dir)
    work = tempfile.mkdtemp(prefix="bramble-winserver-")
    key = os.path.join(work, "id")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "bramble-test", "-f", key], check=True)
    public = open(key + ".pub").read().strip()
    port = at.free_port()
    qemu = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-device", "usb-net,netdev=n0", "-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{port}-:22"]
    g = at.Guest(qemu)
    mon = None
    results = []
    began = time.time()
    pos = [0, 0]

    def monitor(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        end = time.time() + wait
        while time.time() < end:
            g.read(0.02)

    def go(x, y, wait=0.2):
        monitor(f"mouse_move {x - pos[0]} {y - pos[1]}", wait)
        pos[0], pos[1] = x, y

    def keys(text):
        for c in text:
            monitor("sendkey " + {"\n": "ret"}.get(c, c), 0.05)

    def shot(name):
        path = os.path.join(work, name + ".ppm")
        monitor(f"screendump {path}", 0.5)
        for _ in range(100):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            g.read(0.1)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        return pixels(path)

    def serving(since, seconds):
        m = g.wait(rb"windowserver: process (\d+) is serving windows", seconds, since)
        return (int(m.group(1)), m.end()) if m else (None, since)

    def opened(since, seconds, why):
        m = g.wait(rb"desktop: Terminal opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)\r?\n", seconds, since)
        if not m:
            fail(why)
        return tuple(int(v) for v in m.groups()), m.end()

    try:
        first, mark = serving(0, 180)
        if not first:
            fail("launchd did not start the window server")
        if not g.wait(rb"desktop: \d+x\d+ at scale", 60, mark):
            fail("the window server did not draw the login screen")
        for _ in range(50):
            try:
                mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                mon.connect(g.sock)
                break
            except OSError:
                time.sleep(0.1)
        if not g.wait(rb"bramble login: ", 120, 0):
            fail("no login prompt on the serial console")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 20, 0):
            fail("root could not log in over serial")
        results.append(f"launchd started the window server as process {first}")

        mark = len(g.out)
        monitor("mouse_move -3000 -3000", 0.3)
        keys("root\n")
        if not g.wait(rb"desktop: root logged in", 30, mark):
            fail("the desktop login with the default password failed")
        (win, x0, y0, fw, fh), mark = opened(mark, 60, "Terminal did not open a window after login")
        m = g.wait(rb"terminal: window \d+ grid \d+ \d+ \d+ \d+ \d+x\d+ in \d+x(\d+)\r?\n", 30, mark)
        if not m:
            fail("Terminal did not lay out its grid")
        title_h = fh - int(m.group(1))
        g.read(1.0)
        results.append(f"the desktop login opened Terminal window {win}")

        g.check("mkdir -p /root/.ssh; chmod 700 /root/.ssh", [], 0)
        g.check(f"echo '{public}' > /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys", [], 0)
        g.check("sshd start", ["sshd started on port 22"], 0, 120)
        drain = st.Drain(g)
        if not st.ready(port):
            fail("the SSH server did not answer on its port after sshd start")
        ssh = Shell(port, key)
        ssh.expect(b"root@bramble", 300, "ssh did not log in")
        ssh.send(b"echo ssh-before\r")
        ssh.expect(b"\nssh-before", 30, "the ssh shell did not run a command")
        drain.end()
        results.append("an ssh session is open")

        mark = len(g.out)
        g.send("desktop stats\r")
        if not g.wait(rb"frame time: median [\d.]+ ms", 20, mark):
            fail("desktop stats has no frame times with the server")
        g.wait(re.escape(PROMPT), 10, mark)

        go(x0 + fw // 2, y0 + title_h // 2)
        monitor("mouse_button 1", 0.2)
        for _ in range(4):
            go(pos[0] + 30, pos[1] + 20, 0.25)
        g.read(0.5)
        mark = len(g.out)
        killed = time.time()
        g.send(f"launchctl kill KILL {LABEL}\r")
        if not g.wait(rf"windowserver: the window server \(process {first}\) stopped".encode(), 10, mark):
            fail("the kernel did not notice the window server stop")
        second, mark2 = serving(mark, 30)
        if not second:
            fail("launchd did not start the window server again")
        if second == first:
            fail("the same process serves windows after the kill")
        if not g.wait(rb"desktop: root is still logged in; restoring the desktop", 30, mark2):
            fail("the new window server did not restore the logged-in desktop")
        (win2, x1, y1, fw1, fh1), _ = opened(mark2, 30, "the Terminal window did not come back")
        back = time.time() - killed
        monitor("mouse_button 0", 0.3)
        if win2 != win:
            fail(f"the Terminal window came back as {win2}, not {win}")
        if (fw1, fh1) != (fw, fh):
            fail(f"the Terminal window came back at {fw1}x{fh1}, not {fw}x{fh}")
        if (x1, y1) == (x0, y0):
            fail("the dragged window came back at its old place")
        results.append(f"after SIGKILL mid-drag, process {second} was back in {back:.2f} s with window {win} where the drag left it ({x0},{y0} to {x1},{y1})")
        if back > BACK_WITHIN:
            fail(f"the window server took {back:.2f} s to come back, more than {BACK_WITHIN} s")

        g.read(1.0)
        _, _, px = shot("winserver-restarted")
        if sum(px(WIDTH // 2, HEIGHT - 4)) / 3 < 10:
            fail("the screen is black after the restart")
        if sum(px(x1 + fw1 // 2, y1 + title_h + fh1 // 2)) / 3 < 20:
            fail("the Terminal window is not drawn after the restart")
        drain = st.Drain(g)
        ssh.send(b"echo ssh-after\r")
        ssh.expect(b"\nssh-after", 30, "the ssh session did not survive the restart")
        drain.end()
        results.append("the ssh session stayed connected")

        for _ in range(2):
            mark = len(g.out)
            last = second
            g.send(f"launchctl kill KILL {LABEL}\r")
            if not g.wait(rf"windowserver: the window server \(process {last}\) stopped".encode(), 10, mark):
                fail("the kernel did not notice the window server stop")
            nxt, _ = serving(mark, 15)
            if nxt:
                second = nxt
            else:
                break
        mark = len(g.out)
        if not g.wait(rb"windowserver: no window server came back; the text console has the screen", 30, mark - 4096 if mark > 4096 else 0):
            fail("the text console did not take the screen after three failed starts")
        g.check("grep 'com.bramble.windowserver' /var/log/system.log", ["not starting it again"], 0)
        results.append("after three failures within a minute launchd stopped and the text console took over")

        mark = len(g.out)
        g.check(f"launchctl kickstart {LABEL}", [], 0)
        third, mark = serving(mark, 30)
        if not third:
            fail("kickstart did not bring the window server back")
        if not g.wait(rb"desktop: root is still logged in; restoring the desktop", 30, mark):
            fail("the kickstarted window server did not restore the desktop")
        results.append("launchctl kickstart brings it back")

        drain = st.Drain(g)
        ssh.send(b"desktop stats\r")
        ssh.expect(b"input to screen", 30, "desktop stats did not work over ssh")
        ssh.close()
        drain.end()
        stats = bytes(ssh.got).decode(errors="replace")
        for line in stats.splitlines():
            if line.startswith(("frame time", "input to screen", "memory")):
                print(f"stats: {line.strip()}")

        bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", g.out)
        if bad:
            fail("the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace"))
        if b"composited by the display engine" in g.out:
            if b"gpu: sim check" not in g.out:
                fail("the simulated display engine was never checked")
            results.append("the simulated display engine matched the CPU compositor throughout")

        mark = len(g.out)
        g.send("poweroff\r")
        if not g.wait(rb"desktop: shutdown screen bar at", 30, mark):
            fail("the kernel did not draw the shutdown screen")
        g.wait(rb"shutdown: done|power off", 60, mark)
        print(f"\nwindow server restarts: {len(results)} checks in {time.time() - began:.0f} s: " + "; ".join(results))
        return 0
    finally:
        g.proc.kill()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
