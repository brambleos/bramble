#!/usr/bin/env python3
import calendar
import datetime
import importlib.util
import os
import plistlib
import re
import shutil
import subprocess
import sys
import time
from xml.sax.saxutils import escape

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

SHARE = "/usr/share/launchd-test"
CLOCK = calendar.timegm((2026, 12, 9, 10, 14, 56))
PASSWORD = "Launchd-test-9"

LOG = "/System/Library/CoreServices/log.app"
DAEMONS = {
    "test.boot": dict(ProgramArguments=["/bin/sh", "-c", "echo boot-ran $GREETING; pwd"], RunAtLoad=True, WorkingDirectory="/tmp", EnvironmentVariables={"GREETING": "hello-env"}, StandardOutPath="/var/log/test.boot.log", StandardErrorPath="/var/log/test.boot.log"),
    "test.keep": dict(ProgramArguments=[LOG, "stream", "--process", "keep-quiet"], KeepAlive=True, ThrottleInterval=1),
    "test.crash": dict(ProgramArguments=["/bin/sh", "-c", "echo crash-run; exit 3"], KeepAlive={"SuccessfulExit": False}, ThrottleInterval=3),
    "test.interval": dict(ProgramArguments=["/bin/sh", "-c", "echo interval-fired"], StartInterval=2),
    "test.off": dict(ProgramArguments=["/bin/sh", "-c", "echo off-ran"], RunAtLoad=True, Disabled=True),
}
BINARY = dict(Label="test.binary", ProgramArguments=["/bin/sh", "-c", "echo binary-ran"], RunAtLoad=True, StandardOutPath="/var/log/test.binary.log", Notes=b"\x00\x01kept as data", Since=datetime.datetime(2026, 12, 9, 10, 14, 56), Ratio=0.5, Sizes=[1, 255, 65536, -7])
LATER = {
    "test.calendar": dict(ProgramArguments=["/bin/sh", "-c", "echo calendar-fired"], StartCalendarInterval={"Hour": 10, "Minute": 15}),
    "test.user": dict(ProgramArguments=["/bin/sh", "-c", "echo user-ran-$USER-$HOME"], RunAtLoad=True, UserName="alice"),
    "test.agent": dict(ProgramArguments=["/bin/sh", "-c", "echo agent-ran-$USER"], RunAtLoad=True),
    "test.agent2": dict(ProgramArguments=[LOG, "stream", "--process", "agent-quiet"], RunAtLoad=True),
    "test.fill": dict(ProgramArguments=["/bin/sh", "-c", "seq 1 20000"], RunAtLoad=True),
}


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def value(v):
    if isinstance(v, bool):
        return "<true/>" if v else "<false/>"
    if isinstance(v, int):
        return f"<integer>{v}</integer>"
    if isinstance(v, str):
        return f"<string>{escape(v)}</string>"
    if isinstance(v, list):
        return "<array>" + "".join(value(x) for x in v) + "</array>"
    return "<dict>" + "".join(f"<key>{k}</key>{value(x)}" for k, x in v.items()) + "</dict>"


def plist(label, keys):
    body = value({"Label": label, **keys})
    return f'<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0">\n{body}\n</plist>\n'


def make_initrd(system_dir, daemons_dir, cpio):
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    daemons, share = os.path.join(stage, "daemons"), os.path.join(stage, "usr", "share", "launchd-test")
    os.makedirs(daemons)
    os.makedirs(share)
    for name in os.listdir(daemons_dir):
        shutil.copy(os.path.join(daemons_dir, name), daemons)
    for label, keys in DAEMONS.items():
        with open(os.path.join(daemons, label + ".plist"), "w") as f:
            f.write(plist(label, keys))
    with open(os.path.join(daemons, "test.binary.plist"), "wb") as f:
        f.write(plistlib.dumps(BINARY, fmt=plistlib.FMT_BINARY, sort_keys=False))
    for label, keys in LATER.items():
        with open(os.path.join(share, label + ".plist"), "w") as f:
            f.write(plist(label, keys))
    mkcpio = os.path.join(here, "mkcpio.py")
    subprocess.run([sys.executable, "-I", mkcpio, cpio, f"system={system_dir}", f"daemons={daemons}", f"usr=@{os.path.join(stage, 'usr')}"], check=True)


def field(text, name):
    m = re.search(rf"^\s*{re.escape(name)} = (.*?)\r?$", text, re.M)
    return m.group(1) if m else None


def until(g, command, want, seconds, why):
    end = time.time() + seconds
    while True:
        text, _ = g.run(command, 30)
        if want(text):
            return text
        if time.time() > end:
            fail(f"{why}: '{command}' printed {text!r}")
        time.sleep(0.5)


def number(text):
    m = re.search(r"^(\d+)\r?$", text, re.M)
    return int(m.group(1)) if m else 0


def relogin(g):
    mark = len(g.out)
    g.send("exit\r")
    if not g.wait(rb"bramble login: ", 30, mark):
        fail("exit did not log out")
    time.sleep(1.5)
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(re.escape(at.PROMPT), 20, mark):
        fail("root could not log in again")


def main():
    system_dir, daemons_dir, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    for tool in ("launchd", "launchctl", "log", "logger", "sshd", "plutil"):
        if not os.path.isfile(os.path.join(system_dir, tool + ".app")):
            fail(f"{tool}.app is missing from {system_dir}; run make launchd")
    make_initrd(system_dir, daemons_dir, cpio)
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

        text = until(g, "launchctl list", lambda t: "test.boot" in t and "test.keep" in t, 20, "launchd did not load the boot daemons")
        if "PID\tStatus\tLabel" not in text.replace("\r", ""):
            fail(f"launchctl list has no header: {text!r}")
        if "test.off" in text:
            fail("a daemon with Disabled true was loaded at boot")
        text = until(g, "launchctl print system/test.boot", lambda t: "last exit code = 0" in t, 20, "test.boot did not run at boot")
        for want in ("path = /System/Library/LaunchDaemons/test.boot.plist", "program = /bin/sh", "working directory = /tmp", "GREETING => hello-env", "username = root", "runs = 1"):
            if want not in text:
                fail(f"launchctl print system/test.boot lacks {want!r}: {text!r}")
        g.check("launchctl list test.keep", ['"Label" = "test.keep";', '"PID" ='], 0)
        g.check("launchctl print system", ["system = {", "test.boot", "test.keep", "disabled services = {", '"test.off" => disabled'], 0)
        g.check("launchctl print system/no.such.job", ['Could not find service "no.such.job" in domain system'], 113)
        until(g, "cat /var/log/test.boot.log", lambda t: "boot-ran hello-env" in t and "/tmp" in t, 10, "test.boot output did not reach its StandardOutPath")
        results.append("daemons start at boot with their environment, folder and output file")

        until(g, "launchctl print system/test.binary", lambda t: "last exit code = 0" in t, 20, "the binary property list daemon did not run at boot")
        until(g, "cat /var/log/test.binary.log", lambda t: "binary-ran" in t, 10, "test.binary output did not reach its StandardOutPath")
        g.check("plutil -lint /System/Library/LaunchDaemons/test.binary.plist /System/Library/LaunchDaemons/test.boot.plist", ["test.binary.plist: OK", "test.boot.plist: OK"], 0)
        g.check("plutil -convert xml1 -o /tmp/binary.xml /System/Library/LaunchDaemons/test.binary.plist; cat /tmp/binary.xml", ["<key>Label</key>", "<string>test.binary</string>", "<data>", "AAFrZXB0IGFzIGRhdGE=", "<date>2026-12-09T10:14:56Z</date>", "<real>0.5</real>", "<integer>-7</integer>"], 0)
        g.check("plutil -convert binary1 -o /tmp/boot.bin /System/Library/LaunchDaemons/test.boot.plist; head -c 8 /tmp/boot.bin; echo", ["bplist00"], 0)
        g.check("plutil -p /tmp/boot.bin", ['"Label" => "test.boot"', '"RunAtLoad" => true', '"GREETING" => "hello-env"'], 0)
        g.check("plutil -convert json -o - /tmp/boot.bin", ['"Label":"test.boot"', '"RunAtLoad":true'], 0)
        g.check("launchctl bootstrap system /tmp/boot.bin", ["service test.boot is already loaded"], 37)
        g.check("echo nonsense > /tmp/bad.plist; plutil -lint /tmp/bad.plist", ["/tmp/bad.plist: "], 1)
        results.append("a binary property list daemon runs at boot; plutil checks, converts and prints both forms")

        until(g, "grep 'keep-quiet' /var/log/system.log", lambda t: "test.keep[" in t, 10, "test.keep output did not reach the system log")
        g.check("log show --process test.keep", ["Filtering the log data"], 0)
        g.check("grep -c 'kernel\\[0\\]' /var/log/system.log", [], 0)
        results.append("job output and the kernel boot log in /var/log/system.log")

        old = field(g.check("launchctl print system/test.keep", ["state = running"], 0), "pid")
        g.check("launchctl kill SIGKILL system/test.keep", [], 0)
        text = until(g, "launchctl print system/test.keep", lambda t: field(t, "pid") not in (None, old), 15, "KeepAlive did not restart test.keep after a kill")
        if "last terminating signal = SIGKILL" not in text:
            fail(f"test.keep does not show it was killed: {text!r}")
        g.check("grep 'test.keep' /var/log/system.log", ["Service exited due to SIGKILL"], 0)
        results.append("KeepAlive restarts a killed daemon")

        old = field(g.check("launchctl print system/test.keep", ["state = running"], 0), "pid")
        g.check("launchctl kickstart -k system/test.keep", [], 0)
        until(g, "launchctl print system/test.keep", lambda t: "state = running" in t and field(t, "pid") not in (None, old), 15, "kickstart -k did not restart test.keep")
        g.check("launchctl kickstart -p system/test.keep", ["service already running, pid"], 0)
        results.append("kickstart -k gives a new pid")

        time.sleep(4)
        text = g.check("launchctl print system/test.crash", ["last exit code = 3"], 0)
        runs = int(field(text, "runs") or 0)
        if not 2 <= runs <= 4:
            fail(f"test.crash ran {runs} times in about {time.time() - began:.0f} s with ThrottleInterval 3")
        g.check("grep 'test.crash' /var/log/system.log", ["Service exited with abnormal code: 3", "Pushing respawn out by"], 0)
        g.check("launchctl bootout system/test.crash", [], 0)
        if "test.crash" in g.run("launchctl list", 30)[0]:
            fail("test.crash is still listed after bootout")
        results.append(f"a crashing daemon is throttled ({runs} runs)")

        fired = number(g.run("grep -c 'interval-fired' /var/log/system.log", 30)[0])
        until(g, "grep -c 'interval-fired' /var/log/system.log", lambda t: number(t) >= fired + 2, 10, "StartInterval did not fire every 2 s")
        g.check("launchctl print system/test.interval", ["run interval = 2 seconds"], 0)
        results.append("StartInterval fires")

        g.check(f"date -s @{CLOCK}", [], 0)
        g.check(f"launchctl bootstrap system {SHARE}/test.calendar.plist", [], 0)
        g.check("launchctl print system/test.calendar", ["Hour => 10, Minute => 15", "next = 2026-12-09 10:15:00 UTC"], 0)
        until(g, "grep 'calendar-fired' /var/log/system.log", lambda t: "test.calendar[" in t, 15, "StartCalendarInterval did not fire at 10:15")
        g.check("launchctl print system/test.calendar", ["next = 2026-12-10 10:15:00 UTC"], 0)
        results.append("StartCalendarInterval fires at its minute")

        g.check("launchctl bootstrap system /System/Library/LaunchDaemons/test.off.plist", ["service test.off is disabled"], 119)
        g.check("launchctl enable system/test.off", [], 0)
        g.check("launchctl print-disabled system", ['"test.off" => enabled'], 0)
        g.check("cat /root/Library/Preferences/com.bramble.launchd/disabled.plist", ["<key>test.off</key>", "<false/>"], 0)
        g.check("launchctl bootstrap system /System/Library/LaunchDaemons/test.off.plist", [], 0)
        until(g, "grep 'off-ran' /var/log/system.log", lambda t: "test.off[" in t, 10, "test.off did not start once enabled")
        g.check("launchctl disable system/test.off", [], 0)
        g.check("launchctl print-disabled system", ['"test.off" => disabled'], 0)
        g.check("launchctl unload /System/Library/LaunchDaemons/test.off.plist", [], 0)
        g.check("launchctl print system/test.off", [], 113)
        g.check("launchctl load /System/Library/LaunchDaemons/test.off.plist", ["is disabled"], 119)
        g.check("launchctl load -w /System/Library/LaunchDaemons/test.off.plist", [], 0)
        g.check("launchctl print-disabled system", ['"test.off" => enabled'], 0)
        g.check("launchctl unload -w /System/Library/LaunchDaemons/test.off.plist", [], 0)
        g.check("launchctl print-disabled system", ['"test.off" => disabled'], 0)
        results.append("enable, disable, load -w and unload -w are kept in root's Library")

        g.check("launchctl start test.boot", [], 0)
        until(g, "launchctl print system/test.boot", lambda t: "runs = 2" in t and "last exit code = 0" in t, 10, "launchctl start did not run test.boot again")
        g.check("cat /var/log/test.boot.log", ["boot-ran hello-env\r\n/tmp\r\nboot-ran hello-env"], 0)
        old = field(g.check("launchctl print system/test.keep", ["state = running"], 0), "pid")
        g.check("launchctl stop test.keep", [], 0)
        until(g, "launchctl print system/test.keep", lambda t: "state = running" in t and field(t, "pid") not in (None, old), 10, "KeepAlive did not start test.keep again after launchctl stop")
        results.append("start and stop")

        g.check(f"launchctl bootstrap system {SHARE}/test.fill.plist", [], 0)
        until(g, "launchctl print system/test.fill", lambda t: "last exit code = 0" in t, 30, "test.fill did not finish")
        until(g, "ls /var/log", lambda t: "system.log.0" in t, 30, "the system log was not turned over at 512 KiB")
        g.check("grep -c 'turned over the log' /var/log/system.log", [], 0)
        g.check("log show --process test.fill | tail -n 1", ["test.fill[", ": 20000"], 0)
        g.check("log show --process test.fill | wc -l", ["20000"], 0)
        results.append("the system log turns over at 512 KiB and log show reads across files")

        g.check("logger -t mytag hello from syslog", [], 0)
        until(g, "grep 'mytag' /var/log/system.log", lambda t: "mytag: hello from syslog" in t, 10, "a syslog(3) message did not reach the system log")
        g.check("log show --last 5m --process mytag", ["hello from syslog"], 0)
        results.append("syslog(3) through /dev/log and log show")

        g.send("adduser alice\r")
        for prompt in (b"Password for alice: ", b"Type it again: "):
            if not g.wait(re.escape(prompt), 10, len(g.out) - 100):
                fail(f"adduser did not ask {prompt!r}")
            g.send(PASSWORD + "\r")
            time.sleep(0.3)
        if not g.wait(re.escape(at.PROMPT), 10, len(g.out) - 100):
            fail("adduser did not finish")
        g.check("sudo -u alice launchctl bootout system/test.boot", ["Not privileged"], 1)
        g.check("sudo -u alice launchctl kickstart -k system/test.boot", ["Not privileged"], 1)
        g.check("sudo -u alice launchctl print system/test.boot", ["runs = 2"], 0)
        g.check(f"launchctl bootstrap system {SHARE}/test.user.plist", [], 0)
        until(g, "grep 'user-ran' /var/log/system.log", lambda t: "user-ran-alice-/home/alice" in t, 10, "UserName did not run the daemon as alice")
        g.check("launchctl print system/test.user", ["username = alice", "last exit code = 0"], 0)
        results.append("only root changes the system domain; UserName runs as that user")

        g.check(f"mkdir -p /root/Library/LaunchAgents; cp {SHARE}/test.agent.plist {SHARE}/test.agent2.plist /root/Library/LaunchAgents/", [], 0)
        g.check("launchctl print gui/0/test.agent2", [], 113)
        relogin(g)
        until(g, "grep 'agent-ran' /var/log/system.log", lambda t: "test.agent[" in t and "agent-ran-root" in t, 15, "the user agent did not run at login")
        first = field(until(g, "launchctl print gui/0/test.agent2", lambda t: "state = running" in t and "type = LaunchAgent" in t, 15, "the long-running user agent did not start at login"), "pid")
        g.check("sudo -u alice launchctl list", ["PID\tStatus\tLabel"], 0)
        g.check("launchctl print gui/0", ["gui/0 = {", "logged in = true", "test.agent2"], 0)
        relogin(g)
        g.check("grep 'logged out' /var/log/system.log", ["user 0 logged out; stopping 2 agent(s) in gui/0"], 0)
        until(g, "launchctl print gui/0/test.agent2", lambda t: "state = running" in t and field(t, "pid") not in (None, first), 15, "the user agent did not start again at the next login")
        results.append("user agents start at login and stop at logout")

        g.check("launchctl bootout gui/0/test.agent2", [], 0)
        g.check("launchctl print gui/0/test.agent2", [], 113)
        mark = len(g.out)
        t = time.time()
        g.send("poweroff\r")
        try:
            g.proc.wait(20)
        except subprocess.TimeoutExpired:
            fail("poweroff did not end QEMU within 20 s")
        took = time.time() - t
        g.read(0.5)
        if b"did not stop" in g.out[mark:] or took > 8:
            fail(f"launchd did not stop its jobs at poweroff ({took:.1f} s)")
        results.append(f"poweroff stops launchd and its jobs ({took:.1f} s)")
        print(f"\nlaunchd: {len(results)} checks in {time.time() - began:.0f} s: " + ", ".join(results))
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    sys.exit(main())
