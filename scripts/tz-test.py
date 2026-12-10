#!/usr/bin/env python3
import calendar
import datetime
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time
import zoneinfo
from xml.sax.saxutils import escape

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("sd", os.path.join(here, "apps-sd-test.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

SPRING = calendar.timegm((2026, 3, 29, 1, 0, 0))
AUTUMN = calendar.timegm((2026, 10, 25, 1, 0, 0))
NEW_YORK = calendar.timegm((2026, 3, 8, 7, 0, 0))
SHARE = "/usr/share/tz-test"
JOBS = {
    "test.local": {"ProgramArguments": ["/bin/sh", "-c", "echo local-fired; date '+%H:%M %Z'"], "StartCalendarInterval": {"Hour": 9, "Minute": 15}},
    "test.gap": {"ProgramArguments": ["/bin/sh", "-c", "echo gap-fired"], "StartCalendarInterval": {"Hour": 1, "Minute": 30}},
}


def value(v):
    if isinstance(v, int):
        return f"<integer>{v}</integer>"
    if isinstance(v, str):
        return f"<string>{escape(v)}</string>"
    if isinstance(v, list):
        return "<array>" + "".join(value(x) for x in v) + "</array>"
    return "<dict>" + "".join(f"<key>{k}</key>{value(x)}" for k, x in v.items()) + "</dict>"


def plist(label, keys):
    return f'<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0">\n{value({"Label": label, **keys})}\n</plist>\n'


class Zones:
    def __init__(self, root):
        self.root = root

    def zone(self, name):
        with open(os.path.join(self.root, name), "rb") as f:
            return zoneinfo.ZoneInfo.from_file(f, key=name)

    def text(self, name, t):
        d = datetime.datetime.fromtimestamp(t, self.zone(name))
        return d.strftime("%Y-%m-%d %H:%M:%S ") + d.tzname() + " " + d.strftime("%z")

    def tzc(self, name, t):
        d = datetime.datetime.fromtimestamp(t, self.zone(name))
        return f"tzc {t} {self.text(name, t)} dst={int(bool(d.dst()))} mktime=same"



def make_initrd(zi, tz_dir, system_dir, sysapps_dir, daemons_dir):
    share = os.path.join(tz_dir, "share")
    os.makedirs(share, exist_ok=True)
    for label, keys in JOBS.items():
        with open(os.path.join(share, f"{label}.plist"), "w") as f:
            f.write(plist(label, keys))
    cpio = os.path.join(tz_dir, "tz-test.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"apps={tz_dir}/apps", f"system={system_dir}", f"sysapps={sysapps_dir}", f"daemons={daemons_dir}", f"usr/share/zoneinfo=@{zi}", f"usr/share/tz-test=@{share}"], check=True)
    return cpio


def until(g, command, want, seconds, why):
    end = time.time() + seconds
    while time.time() < end:
        start = len(g.out)
        g.send(command + "; echo end $?\r")
        m = g.wait(rb"end (\d+)\r\n", 30, start)
        if m and want in g.out[start:m.start()].decode(errors="replace"):
            g.wait(re.escape(sd.PROMPT), 10, m.end())
            return
        g.wait(re.escape(sd.PROMPT), 10, m.end() if m else start)
        time.sleep(1.0)
    sd.fail(why)


def main():
    zi, tz_dir, system_dir, sysapps_dir, daemons_dir, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:]
    z = Zones(zi)
    make_initrd(zi, tz_dir, system_dir, sysapps_dir, daemons_dir)
    names = [line.split("\t")[2] for line in open(os.path.join(zi, "zone.tab")) if line.strip() and not line.startswith("#")]
    tmp = tempfile.mkdtemp(prefix="bramble-tz-")
    card = sd.card(tmp)
    checks = []
    g = sd.Guest(qemu, tmp, card)
    try:
        sd.login(g)
        if b"tz: time zone UTC (UTC, UTC+0000) from default" not in g.out:
            sd.fail("a blank card did not start in UTC")
        g.run("systemsetup -gettimezone", ["Time Zone: UTC"], 0)
        g.run("readlink /etc/localtime", ["/usr/share/zoneinfo/UTC"], 0)
        g.run("systemsetup -settimezone Mars/Olympus", ["Mars/Olympus is not a time zone"], 1)
        g.run("systemsetup -settimezone", ["usage: systemsetup"], 1)
        g.run("printf 'secret123\\nsecret123\\n' | adduser alice", ["adduser: added alice"], 0)
        g.run("sudo -u alice systemsetup -settimezone Europe/London", ["You need administrator access"], 1)
        g.run("sudo -u alice systemsetup -listtimezones", ["You need administrator access"], 1)
        g.run("sudo -u alice systemsetup -gettimezone", ["Time Zone: UTC"], 0)
        g.run("systemsetup -listtimezones | grep -c /", [f"\r\n{len(set(names))}\r\n"], 0)
        g.run("systemsetup -listtimezones | grep Kathmandu", [" Asia/Kathmandu"], 0)
        checks.append("systemsetup gets, lists and refuses bad zones and non-root users")

        g.run("systemsetup -settimezone Europe/London", ["Set TimeZone: Europe/London"], 0)
        g.run("readlink /etc/localtime", ["/usr/share/zoneinfo/Europe/London"], 0)
        g.run("sudo -u alice systemsetup -gettimezone", ["Time Zone: Europe/London"], 0)
        edges = [SPRING - 1, SPRING, AUTUMN - 1, AUTUMN, AUTUMN + 3599, AUTUMN + 3600]
        for t in edges:
            g.run(f"date -d @{t} '+%F %T %Z %z'", [z.text("Europe/London", t)], 0)
        g.run("tzc.app " + " ".join(map(str, edges)), ["tzc TZ=Europe/London"] + [z.tzc("Europe/London", t) for t in edges], 0)
        checks.append(f"date and a C program agree with Python's zoneinfo at {len(edges)} instants around London's 2026 changes")

        for zone in ["America/New_York", "Asia/Tokyo", "Australia/Lord_Howe"]:
            ts = [NEW_YORK - 1, NEW_YORK, SPRING]
            g.run(f"TZ={zone} date -d @{NEW_YORK} '+%F %T %Z %z'", [z.text(zone, NEW_YORK)], 0)
            g.run(f"TZ={zone} tzc.app " + " ".join(map(str, ts)), [f"tzc TZ={zone}"] + [z.tzc(zone, t) for t in ts], 0)
        g.run(f"TZ=EST5EDT,M3.2.0,M11.1.0 date -d @{NEW_YORK} '+%T %Z'", ["03:00:00 EDT"], 0)
        g.run(f"env TZ=:Asia/Kolkata date -d @{SPRING} '+%T %Z'", ["06:30:00 IST"], 0)
        g.run(f"TZ=UTC date -d @{SPRING} '+%T %Z'", ["01:00:00 UTC"], 0)
        g.run(f"TZ='<+0545>-5:45' tzc.app {SPRING}", ["06:45:00 +0545 +0545"], 0)
        g.run(f"date -u -d @{SPRING} '+%T %Z'", ["01:00:00 UTC"], 0)
        checks.append("TZ=... for one command works for date and for musl")

        g.run("date -s '2026-03-29 01:30'", ["the clocks skip that time"], 1)
        g.run("date -s '2026-03-29 00:59:57'", ["GMT 2026"], 0)
        g.run("sleep 4; date '+%F %T %Z'", ["2026-03-29 02:00:0", " BST"], 0)
        g.run("tzc.app", ["tzc TZ=Europe/London", "2026-03-29 02:00:0", " BST +0100 dst=1"], 0)
        g.run("date -s '2026-07-01 12:00:00'; touch /root/summer.txt; ls -l /root/summer.txt", ["Jul  1 12:00 "], 0)
        g.run("stat /root/summer.txt", ["Modify: 2026-07-01 12:00:0", " +0100"], 0)
        g.run("date -s '2026-12-01 08:00:00'; ls -l /root/summer.txt; uptime -s", ["Jul  1 12:00 ", "2026-12-01 0"], 0)
        checks.append("the clock crosses into summer time live, and ls -l, stat and uptime show local time")

        g.run("systemsetup -settimezone Asia/Kathmandu", ["Set TimeZone: Asia/Kathmandu"], 0)
        g.run("date -s '2026-12-10 09:14:50'", ["+0545 2026"], 0)
        g.run(f"launchctl bootstrap system {SHARE}/test.local.plist", [], 0)
        g.run("launchctl print system/test.local", ["Hour => 9, Minute => 15", "next = 2026-12-10 09:15:00 +0545"], 0)
        until(g, "grep -c local-fired /var/log/system.log", "\r\n1\r\n", 30, "the calendar job did not fire at 09:15 local time")
        g.run("log show --process test.local", ["Dec 10 09:15:", "09:15 +0545"], 0)
        g.run("grep local-fired /var/log/system.log", ["Dec 10 03:30:"], 0)
        g.run("launchctl print system/test.local", ["next = 2026-12-11 09:15:00 +0545"], 0)
        checks.append("a launchd calendar job fired at 09:15 in Kathmandu (03:30 UTC); system.log stays in UTC and log show prints local time")

        g.run("systemsetup -settimezone Europe/London; date -s '2026-03-28 12:00'", [], 0)
        until(g, "grep -c 'time zone is now Europe/London' /var/log/system.log", "\r\n1\r\n", 20, "launchd did not notice the new time zone")
        g.run(f"launchctl bootstrap system {SHARE}/test.gap.plist", [], 0)
        g.run("launchctl print system/test.gap", ["next = 2026-03-29 02:00:00 BST"], 0)
        g.run("launchctl print system/test.local", ["next = 2026-03-29 09:15:00 BST"], 0)
        checks.append("launchd follows a zone change and starts a job whose time is skipped at the change")

        g.run("systemsetup -settimezone Asia/Kathmandu", ["Set TimeZone: Asia/Kathmandu"], 0)
        sd.poweroff(g)
    finally:
        g.close()
    sd.inspect(tmp, card)
    g = sd.Guest(qemu, tmp, card)
    try:
        sd.login(g)
        if b"tz: time zone Asia/Kathmandu (+0545, UTC+0545) from the card" not in g.out:
            sd.fail("the time zone was not read back from the card at boot")
        g.run("systemsetup -gettimezone", ["Time Zone: Asia/Kathmandu"], 0)
        g.run("readlink /etc/localtime", ["/usr/share/zoneinfo/Asia/Kathmandu"], 0)
        g.run(f"date -d @{SPRING} '+%F %T %Z'", [z.text("Asia/Kathmandu", SPRING)[:-6]], 0)
        g.run(f"tzc.app {SPRING}", ["tzc TZ=Asia/Kathmandu", z.tzc("Asia/Kathmandu", SPRING)], 0)
        checks.append("the zone was kept on the card across a restart")
        sd.poweroff(g)
    finally:
        g.close()
    sd.inspect(tmp, card)
    print("\nPASS: tz: " + "; ".join(checks) + "; fsck_msdos found the card clean")


if __name__ == "__main__":
    main()
