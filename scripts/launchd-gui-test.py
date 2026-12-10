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
spec = importlib.util.spec_from_file_location("persist_test", os.path.join(here, "persist-test.py"))
pt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pt)

spec = importlib.util.spec_from_file_location("launchd_test", os.path.join(here, "launchd-test.py"))
lt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lt)

ITEM = "/root/Library/LaunchAgents/com.bramble.loginitem.calendar.plist"
TERMFILE = "/Applications/termfile.app"
ORDER = {
    "test.base": dict(ProgramArguments=[TERMFILE, "-a", "base", "/root/order.txt"], RunAtLoad=True, ExitTimeOut=5),
    "test.needs": dict(ProgramArguments=[TERMFILE, "-a", "-w", "1", "needs", "/root/order.txt"], RunAtLoad=True, ExitTimeOut=5, DependsOn="test.base"),
}


def make_initrd(cpio, system, sysapps, daemons, apps, usr):
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    for name in os.listdir(daemons):
        shutil.copy(os.path.join(daemons, name), stage)
    for label, keys in ORDER.items():
        with open(os.path.join(stage, label + ".plist"), "w") as f:
            f.write(lt.plist(label, keys))
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"system={system}", f"sysapps={sysapps}", f"daemons={stage}", f"apps={apps}", f"usr=@{usr}"], check=True)


def login(g):
    g.expect("desktop: ", "the desktop did not start", 90)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "login failed")
    g.expect("terminal: tab 1 opened", "no terminal window after login")
    g.pump(None, 1.0)


def last(g, pattern, seconds=10):
    end = time.time() + seconds
    while True:
        found = re.findall(pattern.encode() + rb"\r?\n", g.out)
        if found:
            return found[-1]
        if time.time() > end:
            raise AssertionError(f"no {pattern!r} in the output")
        g.pump(None, 0.2)


def numbers(g, pattern):
    return [int(v) for v in last(g, pattern)]


def screen(g, name):
    path = os.path.join(g.tmp, name + ".ppm")
    if os.path.exists(path):
        os.remove(path)
    g.send(f"screendump {path}", 0.3)
    for _ in range(40):
        if os.path.exists(path) and os.path.getsize(path) >= pt.WIDTH * pt.HEIGHT * 3:
            break
        g.pump(None, 0.1)
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    if os.environ.get("BRAMBLE_SHOTS"):
        shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
    w = int(m[1])
    return lambda x, y: sum(data[m.end() + (y * w + x) * 3:m.end() + (y * w + x) * 3 + 3]) / 3


def line(g, prefix, why, seconds=30):
    end = time.time() + seconds
    while time.time() < end:
        m = re.search(re.escape(prefix).encode() + rb"[^\r\n]*\r?\n", g.out[g.mark:])
        if m:
            g.mark += m.end()
            return m[0].decode(errors="replace").strip()
        g.pump(None, 0.2)
    raise AssertionError(f"{why}: did not see {prefix!r}")


def settings_users(g):
    dock = [int(v) for v in last(g, r"desktop: dock at ([\d ]+)").split()]
    g.click(dock[5], dock[-1])
    g.expect("desktop: System Settings opened", "System Settings did not open")
    g.expect("settings: panes at ", "System Settings did not draw its panes")
    g.pump(None, 0.8)
    fx, fy, fw, fh = numbers(g, r"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)")
    top = fy + fh - int(last(g, r"settings: content \d+x(\d+)"))
    panes = [int(v) for v in last(g, r"settings: panes at ([\d ]+)").split()]
    g.click(fx + panes[0], top + panes[-2])
    g.expect("settings: pane Users & Groups", "the Users & Groups pane did not open")
    g.expect("settings: login items add at ", "the Users & Groups pane has no Login Items button")
    return fx, top


def items(qemu):
    tmp = tempfile.mkdtemp(prefix="bramble-loginitems-")
    results = []
    try:
        sd = pt.card(tmp)
        g = pt.Guest(qemu, tmp, sd)
        try:
            login(g)
            g.shell()
            g.serial("launchctl print gui/0 | grep desktop\n")
            g.expect("on the desktop = true", "launchd did not see the desktop login")
            fx, top = settings_users(g)
            x, y = numbers(g, r"settings: login items add at (\d+) (\d+)")
            g.click(fx + x, top + y)
            g.expect("settings: login item choice calendar.app at ", "Add Login Item did not offer Calendar")
            x, y = numbers(g, r"settings: login item choice calendar\.app at (\d+) (\d+)")
            g.click(fx + x, top + y)
            g.expect("login items: root opens /System/Applications/calendar.app at login", "choosing Calendar did not make a login item")
            g.expect("settings: login item calendar.app remove at ", "the new login item is not listed")
            results.append("Settings adds Calendar as a login item")
            g.serial(f"cat {ITEM}; plutil -lint {ITEM}\n")
            g.expect("<string>/System/Applications/calendar.app</string>", "the login item file does not name Calendar")
            g.expect(f"{ITEM}: OK", "plutil -lint did not accept the login item")
            g.send("sendkey meta_l-q", 0.8)
            g.send("sendkey meta_l-shift-q", 0.8)
            g.send("sendkey ret", 0.8)
            g.expect("desktop: root logged out", "log out did not finish")
            g.serial("launchctl print gui/0 | grep desktop\n")
            g.expect("on the desktop = false", "launchd still thinks root is on the desktop")
            g.pump(None, 2.0)
            g.type("root\n")
            g.expect("desktop: root logged in", "the second login failed")
            m = None
            end = time.time() + 30
            while time.time() < end and not m:
                m = re.search(rb"desktop: started calendar\.app as process \d+ \(pid (\d+)\) for launchd", g.out[g.mark:])
                g.pump(None, 0.3)
            if not m:
                raise AssertionError("Calendar did not open at the second login")
            pid = int(m[1])
            g.expect("desktop: Calendar opened window", "Calendar did not open a window")
            g.serial("launchctl print gui/0/com.bramble.loginitem.calendar\n")
            g.expect(f"pid = {pid}", "launchd does not track the Calendar pid")
            g.serial("grep loginitem.calendar /var/log/system.log | tail -n 2\n")
            g.expect("opened /System/Applications/calendar.app on the desktop", "the system log does not say launchd opened Calendar")
            results.append(f"Calendar opens at the next desktop login as pid {pid}, tracked by launchd")
            g.serial("launchctl kill TERM gui/0/com.bramble.loginitem.calendar\n")
            g.expect("quitting calendar.app", "kill did not ask Calendar to quit")
            g.pump(None, 2.0)
            g.serial("launchctl print gui/0/com.bramble.loginitem.calendar | grep -e state -e 'last exit'\n")
            g.expect("state = not running", "launchd did not notice Calendar quit")
            results.append("launchd sees the app quit")
            fx, top = settings_users(g)
            x, y = numbers(g, r"settings: login item calendar\.app remove at (\d+) (\d+)")
            g.click(fx + x, top + y)
            g.expect("login items: root no longer opens /System/Applications/calendar.app at login", "Remove did not take Calendar out of the login items")
            g.serial(f"ls {ITEM}\n")
            g.expect("No such file", "the login item file is still there")
            results.append("Settings removes it")
            g.send("sendkey power", 0.8)
            g.expect("desktop: power key; asking to shut down", "the power key did not ask to shut down")
            g.send("sendkey ret", 0.3)
            g.expect("shutdown: powering off", "confirming did not shut down")
            g.expect("desktop: shutdown screen bar at ", "the desktop did not show shutdown progress")
            g.expect("shutdown: unmounted", "the file systems were not finished")
            g.expect("System halted", "the system did not halt")
            results.append("the power key asks, then shuts down with progress on the screen")
        finally:
            g.close()
        pt.inspect(tmp, sd)
        results.append("the card is clean")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nPASS: login items: " + ", ".join(results))
    return 0


def card(qemu):
    tmp = tempfile.mkdtemp(prefix="bramble-shutdown-")
    results = []
    try:
        sd = pt.card(tmp)
        g = pt.Guest(qemu, tmp, sd)
        try:
            login(g)
            g.shell()
            g.serial("launchctl print system/test.needs | grep -e depends -e state; launchctl print system/test.base | grep -e needed -e state\n")
            g.expect("depends on = test.base", "test.needs does not show its dependency")
            g.expect("needed by = test.needs", "test.base does not show what needs it")
            g.serial("termfile -d plain /root/plain-term.txt\n")
            g.expect("termfile: plain running as pid", "the background termfile did not start")
            g.serial("termfile -d -i stubborn /root/stubborn-term.txt\n")
            g.expect("termfile: stubborn running as pid", "the stubborn termfile did not start")
            g.serial("tmux new-session -d -s keep termfile tmux /root/tmux-term.txt; tmux ls\n")
            g.expect("keep: 1 windows", "tmux did not start a detached session")
            g.pump(None, 1.0)
            g.serial("ps ax | grep -c termfile\n")
            g.serial("reboot\n")
            g.expect("shutdown: restarting", "reboot did not start the shutdown")
            g.expect("shutdown: asked launchd to stop its 3 job(s)", "launchd did not have the two daemons and the window server to stop")
            g.expect("desktop: shutdown screen bar at ", "the desktop did not show restart progress")
            bx, by, bw, bh = numbers(g, r"desktop: shutdown screen bar at (\d+) (\d+) (\d+)x(\d+)")
            term = line(g, "shutdown: sent SIGTERM to ", "no SIGTERM was sent")
            for name in ("termfile", "tmux"):
                if name not in term:
                    raise AssertionError(f"{name} was not sent SIGTERM: {term}")
            g.pump(None, 1.5)
            px = screen(g, "restart-progress")
            if px(pt.WIDTH // 2, 20) > 30 or px(bx + 2, by + bh // 2) < 150 or px(bx + bw - 3, by + bh // 2) > 150:
                raise AssertionError("the restart screen does not show a black screen with a part-filled bar")
            g.expect("shutdown: sent SIGKILL to 1 process(es) still running after 5 s: termfile", "the stubborn process was not killed after the grace time")
            g.expect("shutdown: unmounted", "the file systems were not finished")
            results.append(f"reboot sent SIGTERM to the background termfile and the detached tmux, showed progress, then SIGKILL to the one that ignored it")
            g.expect("desktop: ", "the system did not start again after reboot", 120)
            results.append("QEMU restarted the board")
            login(g)
            g.shell()
            g.serial("cat /root/plain-term.txt /root/tmux-term.txt /root/stubborn-term.txt\n")
            for tag in ("plain", "tmux", "stubborn"):
                g.expect(f"{tag} got SIGTERM", f"the {tag} SIGTERM file is not on the card after the restart")
            results.append("the files the SIGTERM handlers wrote are on the card after the restart")
            g.serial("cat /root/order.txt; echo order-end\n")
            g.expect("\norder-end", "cat /root/order.txt did not finish")
            got = re.findall(rb"(needs|base) got SIGTERM", g.out[g.mark - 400:g.mark])
            if got[:2] != [b"needs", b"base"]:
                raise AssertionError(f"launchd did not stop test.needs before test.base: {got!r}")
            results.append("launchd stopped test.needs, which depends on test.base, before test.base")
            g.serial("poweroff\n")
            g.expect("System halted", "poweroff did not halt")
        finally:
            g.close()
        listing = pt.inspect(tmp, sd)[2]
        for want in ("/root/plain-term.txt", "/root/tmux-term.txt", "/root/stubborn-term.txt"):
            if want not in listing:
                raise AssertionError(f"{want} is not in the card store")
        results.append("the card is clean and holds the three files")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nPASS: shutdown: " + ", ".join(results))
    return 0


def main():
    mode, cpio = sys.argv[1], sys.argv[2]
    system, sysapps, daemons, apps, usr = sys.argv[3:8]
    qemu = sys.argv[8:]
    for tool in ("launchd", "launchctl", "plutil"):
        if not os.path.isfile(os.path.join(system, tool + ".app")):
            print(f"FAIL: {tool}.app is missing from {system}")
            return 1
    for app in ("termfile.app", "tmux.app"):
        if not os.path.isfile(os.path.join(apps, app)):
            print(f"FAIL: {app} is missing from {apps}")
            return 1
    make_initrd(cpio, system, sysapps, daemons, apps, usr)
    return items(qemu) if mode == "items" else card(qemu)


if __name__ == "__main__":
    sys.exit(main())
