#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("fw_test", os.path.join(here, "fw-test.py"))
fw = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fw)

LIMIT = 900
GUEST = "10.0.2.15"
PORTS = (22, 2222, 2223, 2224)
OTHER = ("<plist version=\"1.0\"><dict><key>Label</key><string>test.other</string><key>ProgramArguments</key><array>"
         + "".join(f"<string>{a}</string>" for a in ["/Applications/dropbear.app", "-F", "-E", "-R", "-p", "2224"]) + "</array><key>RunAtLoad</key><true/></dict></plist>")


def ssh(port, key, args, seconds=300):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60",
           "-i", key, "-o", "IdentitiesOnly=yes", "-o", "PreferredAuthentications=publickey", "-o", "BatchMode=yes", "root@127.0.0.1"]
    env = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    try:
        return subprocess.run(cmd + args, capture_output=True, timeout=seconds, env=env)
    except subprocess.TimeoutExpired:
        return None


def login(g, fwd, port, key, why):
    t = time.time()
    r = ssh(fwd[port], key, ["echo", f"in-$USER-{port}"])
    if r is None or f"in-root-{port}".encode() not in r.stdout or r.returncode != 0:
        g.fail(f"{why}: ssh to port {port} failed: {r and (r.returncode, r.stdout, r.stderr)!r}")
    print(f"\n[sshpane-test] {why}: logged in from the Mac on port {port} ({time.time() - t:.1f} s)")


def ports(g, fwd, want, why):
    for port, state in want.items():
        got = "silent"
        for _ in range(10):
            got = fw.probe(fwd[port], 3.0)
            if (state == "open" and got.startswith("open: SSH-2.0-")) or (state != "open" and got == state):
                break
            time.sleep(0.5)
        else:
            g.fail(f"{why}: port {port} was {got!r}, expected {state}")
        print(f"\n[sshpane-test] {why}: port {port} {got}")


def shown(g, on, port, status, why, seconds=40, blocked=0):
    want = f"settings: remote login {on} port {port} busy 0 blocked {blocked}: "
    end = time.time() + seconds
    while time.time() < end:
        found = list(re.finditer(rb"settings: remote login \d port \d* busy \d blocked \d: [^\r\n]*", g.out))
        before = [m for m in found if m.start() < g.mark]
        for m in found[len(before) - 1 if before else 0:]:
            text = m.group().decode(errors="replace")
            if text.startswith(want) and status in text:
                g.mark = max(g.mark, m.end())
                return text
        g.pump(None, 0.5)
    g.fail(f"{why}: System Settings never showed {want!r} with {status!r}")


def spot(g, where, name, why):
    fx, top, content = where
    for _ in range(30):
        spots = re.findall(rf"settings: remote login {name} at (\d+) (-?\d+)".encode(), g.out)
        if not spots:
            g.pump(None, 0.5)
            continue
        x, y = int(spots[-1][0]), int(spots[-1][1])
        if 70 < y < content - 20:
            return fx + x, top + y
        g.monitor(f"mouse_move {fx + 400 - g.pos[0]} {top + content // 2 - g.pos[1]}", 0.2)
        g.pos = (fx + 400, top + content // 2)
        for _ in range(min(10, (abs(y - content // 2) + 35) // 36)):
            g.monitor(f"mouse_move 0 0 {-1 if y >= content - 20 else 1}", 0.1)
        g.pump(None, 0.8)
    g.fail(f"{why}: the Remote Login {name} was not shown")


def click(g, where, name, why):
    x, y = spot(g, where, name, why)
    g.click(x, y)


def port_field(g, where, old, new, why):
    click(g, where, "port", why)
    g.pump(None, 0.5)
    for _ in old:
        g.monitor("sendkey backspace", 0.05)
    g.type(new)
    g.pump(None, 0.5)


def boot(g):
    g.expect("keeps every folder on the card", "the card was not used")
    g.expect("desktop: ", "the desktop did not start", 120)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "the desktop login failed")
    g.pump(None, 1.0)
    fw.serial_shell(g)
    g.until("ip addr", f"inet {GUEST}/24", "no DHCP address on the USB network", 60)


def first(qemu, fwd, key, public):
    g = fw.Guest(qemu, LIMIT)
    try:
        boot(g)
        g.run("mkdir -p /root/.ssh; chmod 700 /root/.ssh", fw.PROMPT, "mkdir ~/.ssh failed")
        g.run(f"echo '{public}' > /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys; echo keyed", "keyed", "authorized_keys could not be written")
        ports(g, fwd, {22: "refused", 2222: "refused"}, "Remote Login off on a new card")
        where = fw.settings_window(g)
        shown(g, 0, 22, "Remote Login is off.", "the pane at the start")
        port_field(g, where, "22", "2222", "typing port 2222")
        click(g, where, "switch", "turning Remote Login on")
        g.expect("remote login: switching on (port 2222)", "the switch did not ask for Remote Login on port 2222")
        shown(g, 1, 2222, f"Remote Login on: ssh -p 2222 root@{GUEST}", "Remote Login on in System Settings", 60)
        ports(g, fwd, {2222: "open", 22: "refused"}, "Remote Login on port 2222")
        login(g, fwd, 2222, key, "Remote Login switched on in System Settings")
        g.run("sshd status; launchctl print-disabled system", '"com.bramble.sshd" => enabled', "the shell does not see Remote Login on")
        if "sshd is running (port 2222, pid" not in g.out[-600:].decode(errors="replace"):
            g.fail("sshd status does not show the server on port 2222")
        port_field(g, where, "2222", "2223", "typing port 2223")
        g.monitor("sendkey ret", 0.3)
        g.expect("remote login: switching on (port 2223)", "Return in the port field did not change the port")
        shown(g, 1, 2223, f"Remote Login on: ssh -p 2223 root@{GUEST}", "the port changed to 2223", 60)
        ports(g, fwd, {2223: "open", 2222: "refused"}, "port changed to 2223")
        login(g, fwd, 2223, key, "after the port change")
        g.run("cat /root/.dropbear/port", "2223", "the port file does not hold 2223")
        g.run("rm -f /root/other.plist; echo cleared", "cleared", "rm failed")
        for k in range(0, len(OTHER), 60):
            g.run(f"printf '%s' '{OTHER[k:k + 60]}' >> /root/other.plist; echo part={k}", f"part={k}", "the job file could not be written")
        g.run("launchctl load -F /root/other.plist; echo other=$?", "other=0", "a second server on port 2224 did not start")
        ports(g, fwd, {2224: "open", 2223: "open"}, "a second server listening on port 2224")
        port_field(g, where, "2223", "2224", "typing a port in use")
        g.monitor("sendkey ret", 0.3)
        g.expect("settings: remote login note: Port 2224 is already in use by another program.", "a port in use was not refused")
        g.monitor("sendkey esc", 0.3)
        g.run("sshd enable 2224", "sshd: port 2224 is already in use by another program", "sshd enable did not refuse a port in use")
        g.run("launchctl bootout system/test.other; echo killed=$?", "killed=0", "the second server could not be stopped")
        shown(g, 1, 2223, f"Remote Login on: ssh -p 2223 root@{GUEST}", "Remote Login was not left on port 2223", 20)
        g.run("socketfilterfw --setglobalstate on", "Firewall is enabled.", "the firewall did not turn on")
        ports(g, fwd, {2223: "open"}, "firewall on, the SSH rule follows port 2223")
        g.run("socketfilterfw --setblockall on", "block all state set to enabled", "block all did not turn on")
        shown(g, 1, 2223, "Remote Login on: ssh -p 2223", "the pane did not warn that the firewall blocks port 2223", 20, 1)
        ports(g, fwd, {2223: "refused"}, "block all incoming connections")
        g.run("socketfilterfw --setblockall off", "block all state set to disabled", "block all did not turn off")
        shown(g, 1, 2223, "Remote Login on", "the firewall warning did not go away", 20)
        click(g, where, "switch", "turning Remote Login off")
        g.expect("remote login: switching off (port 2223)", "the switch did not ask for Remote Login off")
        shown(g, 0, 2223, "Remote Login is off.", "Remote Login off in System Settings", 60)
        ports(g, fwd, {2223: "refused", 2222: "refused"}, "Remote Login off")
        g.run("sshd status; launchctl print-disabled system", '"com.bramble.sshd" => disabled', "the shell does not see Remote Login off")
        g.run("sshd enable 2222", "sshd started on port 2222", "sshd enable 2222 failed in the shell")
        shown(g, 1, 2222, f"Remote Login on: ssh -p 2222 root@{GUEST}", "the pane did not follow sshd enable in the shell", 20)
        g.run("sshd set off 2223", "sshd is off and will not start at boot", "sshd set off failed in the shell")
        shown(g, 0, 2223, "Remote Login is off.", "the pane did not follow sshd set off in the shell", 20)
        g.run("echo 2222 > /root/.dropbear/start-at-boot; echo saved", "saved", "the old start-at-boot file could not be written")
        g.write("poweroff\r")
        g.expect("Shutting down", "poweroff did not start")
        g.pump(None, 2.0)
    finally:
        g.close()


def second(qemu, fwd, key):
    g = fw.Guest(qemu, LIMIT)
    try:
        boot(g)
        ports(g, fwd, {2222: "open"}, "carried-over setting with the firewall on, before System Settings opened")
        login(g, fwd, 2222, key, "SSH carried over from start-at-boot")
        g.run("ls /root/.dropbear; socketfilterfw --getglobalstate", "Firewall is enabled.", "the firewall was not kept")
        if "start-at-boot" in g.out[-400:].decode(errors="replace"):
            g.fail("the old start-at-boot file was not removed")
        fw.settings_window(g)
        shown(g, 1, 2222, f"Remote Login on: ssh -p 2222 root@{GUEST}", "the pane did not show the carried-over setting")
        g.run("sshd set off; socketfilterfw --setglobalstate off", "Firewall is disabled.", "cleanup failed")
        g.write("poweroff\r")
        g.expect("Shutting down", "poweroff did not start")
        g.pump(None, 2.0)
    finally:
        g.close()


def main():
    qemu = sys.argv[1:]
    if not shutil.which("ssh") or not shutil.which("ssh-keygen"):
        print("FAIL: ssh and ssh-keygen are needed on this machine")
        return 1
    tmp = tempfile.mkdtemp(prefix="bramble-sshpane-")
    try:
        key = os.path.join(tmp, "id")
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "bramble-test", "-f", key], check=True)
        public = open(key + ".pub").read().strip()
        sd = fw.card(tmp)
        fwd = {p: fw.free_port() for p in PORTS}
        net = ",".join(f"hostfwd=tcp:127.0.0.1:{h}-:{p}" for p, h in fwd.items())
        qemu = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-global", f"bcm2835-fb.xres={fw.WIDTH}", "-global", f"bcm2835-fb.yres={fw.HEIGHT}", "-device", "usb-net,netdev=n0", "-netdev", f"user,id=n0,{net}"]
        first(qemu, fwd, key, public)
        second(qemu, fwd, key)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nPASS: Remote Login switched on in System Settings on port 2222 and logged in from the Mac, port changed to 2223 and logged in again,"
          " a port in use refused, the firewall warning and the SSH rule following the port, switched off and the port closed,"
          " sshd enable and sshd set off in the shell shown in the pane, and an old start-at-boot file carried over at the next start with the firewall on")
    return 0


if __name__ == "__main__":
    sys.exit(main())
