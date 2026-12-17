#!/usr/bin/env python3
"""Login items on the Wyse, from the command that writes one to the app that opens.

Usage: python3 -I scripts/wyse-loginitem-test.py STICK.img [--work DIR]

The x86 build answered ENOSYS for `bramble_open_app` (1049), and launchd starts a
login item with that call (system/launchd/src/seats.rs), so on this board the
login-item commands refused the job: an item written down could never be run.
Both boards now answer the call with the same code, so this asks the questions
that answer raises.

  refusal    does `ctl loginitems` still refuse, and does the app appear?
  one file   does adding the same app twice write one plist and not two?
  launchd    has launchd read the job, and does it name it?
  at login   logged in on the desktop, does the item open once, and only once?
  again      a second login, a second start; a remove, and no third?
  pane       the System Settings sheet that reads the same answer, photographed
  gone       an item whose app is not in the machine must not stop the login
  crash      an app that dies at once must not be started over and over

The machine is the stage 3 stick, because that is the image carrying the test app
(`clogin.app`, which is `cpidfd.app` packed as an app with windows). The boot, the
console login, handing the screen to the desktop and answering the desktop's own
login window are the installer app test's, imported and not copied: one account
in QEMU of how to get a Wyse to a desktop session.

Nothing here is read from the screen except through the screendump, and no answer
is taken from an exit code alone: every check wants the line the machine said.
"""

import argparse
import importlib.util
import os
import re
import shutil
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("iat", os.path.join(HERE, "wyse-installer-app-test.py"))
ia = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ia)

APP = "/Applications/clogin.app"
GONE = "/Applications/gone-app.app"
LABEL = "com.bramble.loginitem.clogin"
AGENT = f"/root/Library/LaunchAgents/{LABEL}.plist"
MARK = "/tmp/clogin-ran.txt"
CRASH = "/tmp/clogin-crash.txt"
OPENED = re.compile(r"started clogin\.app as process \d+ \(pid (\d+)\) for launchd")

rows = []


def check(ok, what, evidence=""):
    rows.append((bool(ok), what, evidence))
    print(f"  {'ok  ' if ok else 'FAIL'} {what}" + (f"  [{evidence}]" if evidence else ""), flush=True)
    return bool(ok)


def shell(g, line, seconds=25.0):
    """One line to the console, and what the machine said back.

    `ask` is the installer test's: it waits for the shell to come back to its
    prompt and says plainly when the machine is not there any more. A fixed pause
    cannot tell those two apart, and a count read before its answer landed reads
    as the number on the line above it, which is how two rows went wrong first.
    """
    out = re.sub(r"\s+", " ", g.ask(line, timeout=seconds))
    if not out.strip():
        # `ask` cuts its answer before the prompt, so an empty block is the shell
        # never coming back to the prompt: the line went astray on the way in, or
        # the machine stopped. Say which it cannot tell, and take the line back.
        g.key("ctrl-c", 0.8)
        check(False, f"the console answered nothing to {line!r}",
              "live" if not g.ended() else "the machine is gone")
    return out


def counted(g, pipeline, label):
    """`pipeline`, with its count behind a word. There is no `sed` in the image,
    and a `grep -c` of nothing exits 1, so the shell prints the label and the
    number itself, and the caller looks for that word and no other."""
    return shell(g, f"printf '{label} %s\\n' \"$({pipeline})\"")


def logged_in(g, seconds=120):
    g.type("root", enter=False)
    g.key("ret", 6.0)
    end = time.time() + seconds
    while time.time() < end:
        if "desktop: root logged in" in g.since():
            return True
        g.pump(0.5)
    return False


def logged_out(g, seconds=60):
    for key in ("meta_l-q", "meta_l-shift-q", "ret"):
        g.key(key, 1.0)
    end = time.time() + seconds
    while time.time() < end:
        if "desktop: root logged out" in g.since():
            return True
        g.pump(0.5)
    return False


def lines_in(g, path):
    """How many lines the marker has. Asked as `wc -l FILE`, which prints the
    number before the name: no quotes in the line for a lost character to
    unbalance, and no file is no lines."""
    out = shell(g, f"wc -l {path}")
    m = re.match(r"\s*(\d+) ", out)
    return int(m.group(1)) if m else 0


def waits(g, path, want, seconds):
    """Read the count until it reaches `want`, or until the seconds are up."""
    end = time.time() + seconds
    n = 0
    while time.time() < end:
        n = lines_in(g, path)
        if n >= want:
            return n
        time.sleep(1)
    return n


def write_plist(g, path, label, program_keys):
    """One property list, typed as a here document.

    `ctl loginitem add` writes the file for a real app. The two cases this test
    has to make by hand are an item whose app is not in the machine and an app
    that dies the moment it opens; neither is something the command offers.
    """
    q = chr(34)
    body = [f"<?xml version={q}1.0{q} encoding={q}UTF-8{q}?>",
            f"<!DOCTYPE plist PUBLIC {q}-//Apple//DTD PLIST 1.0//EN{q} "
            f"{q}http://www.apple.com/DTDs/PropertyList-1.0.dtd{q}>",
            f"<plist version={q}1.0{q}>", "<dict>",
            f"<key>Label</key><string>{label}</string>"]
    body += program_keys
    body += ["<key>RunAtLoad</key><true/>",
             "<key>LimitLoadToSessionType</key><string>Aqua</string>",
             "</dict>", "</plist>"]
    g.now()
    g.send_line(f"cat > {path} <<'PLIST'")
    for line in body:
        g.send_line(line)
    g.send_line("PLIST")
    g.pump(1.5)
    return re.sub(r"\s+", " ", g.since())


def run(g, it):
    it.login()
    check(True, "the desktop took the account")

    # ---- the answer that used to be a refusal
    out = counted(g, "ctl loginitems | grep -c 'not yet'", "refusals")
    check("refusals 0" in out, "`ctl loginitems` no longer refuses", out[-70:])
    out = counted(g, f"ctl loginitems | grep -c '{APP}'", "offered")
    check("offered 1" in out, "the app is offered as a login item", out[-70:])

    # ---- one item, one file
    out = shell(g, f"ctl loginitem add {APP}; ctl loginitem add {APP}", 6.0)
    n = out.count("opens /Applications/clogin.app at login")
    check(n == 1, "adding it twice says it once, and the second time changes nothing",
          f"{n} welcome lines")
    out = counted(g, "ls /root/Library/LaunchAgents | wc -l", "files")
    check("files 1" in out, "one item is one file", out[-60:])
    out = counted(g, f"grep -c '<key>RunAtLoad</key>' {AGENT}", "runatload")
    check("runatload 1" in out, "the plist launchd reads asks for a start at login", out[-60:])
    # The job is not in the printout yet: a LaunchAgent belongs to a GUI session,
    # and launchd loads a user's agents when that user is on the desktop, so the
    # label is asked for below, after the login that should have it.

    # ---- an app that is not in the machine is refused when it is asked for
    out = shell(g, f"ctl loginitem add {GONE}")
    check(f"{GONE} is not there" in out, "an app that is not there cannot be made a login item",
          out[-80:])

    # ---- the desktop, the login, the app. What is measured is the *difference*
    # the login makes, because an item written while the user is already on the
    # desktop can be started by the same login that reads it, and a count from
    # zero would be counting that too.
    shell(g, f"rm -f {MARK}", 1.0)
    written = lines_in(g, MARK)
    check(logged_out(g), "root logged out of the desktop")
    check(logged_in(g), "root logged in again")
    pid = None
    end = time.time() + 60
    while time.time() < end and pid is None:
        m = OPENED.search(g.since())
        if m:
            pid = m.group(1)
        g.pump(0.5)
    check(pid is not None, "launchd opened the login item at the login",
          "no `for launchd` line" if pid is None else f"pid {pid}")
    time.sleep(3)
    out = shell(g, f"launchctl print gui/0/{LABEL} 2>&1 | head -8", 6.0)
    check("Could not find" not in out and LABEL in out.lower(),
          "launchd has the job loaded under its label", out[:110])
    opened = waits(g, MARK, written + 1, 45)
    check(opened - written == 1, "one login, one start",
          f"{written} lines before the login, {opened} after it")

    # ---- a second login: exactly one more start
    check(logged_out(g), "root logged out again")
    check(logged_in(g), "root logged in a second time")
    end = time.time() + 60
    while time.time() < end and lines_in(g, MARK) < opened + 1:
        g.pump(0.5)
    time.sleep(4)
    again = lines_in(g, MARK)
    check(again - written == 2, "two logins, two starts, and no more",
          f"{again - written} starts for two logins")

    # ---- the pane in System Settings. The app takes the pane as its argument
    # (sdk/apps/settings/src/main.rs, `pane_from`); Login items is a card on the
    # Users & Groups sheet, and every row it draws it also prints with the place
    # on the screen where that row is.
    out = counted(g, "ctl loginitems | grep -c \'^item\'", "items")
    check("items 1" in out, "one item is listed for the pane to read", out[-60:])
    g.now()
    shell(g, "/System/Applications/settings.app users", 8.0)
    m = None
    end = time.time() + 60
    while time.time() < end and m is None:
        m = re.search(r"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)",
                      g.since())
        g.pump(0.5)
    if check(m is not None, "System Settings opened on the desktop",
             "" if m else "no window line for the app"):
        x, y, w, h = (int(v) for v in m.groups())
        row = None
        end = time.time() + 30
        while time.time() < end and row is None:
            row = re.search(r"settings: login item (\S+) (\S+) at (\d+) (\d+)", g.since())
            g.pump(0.5)
        g.shot("login-item-pane", f"System Settings at {x} {y} {w}x{h}, one login item")
        check(row is not None, "the pane printed its Login items row",
              "" if row else "the app printed no login item row")
        if row:
            print(f"  note  the row is at {row.group(3)} {row.group(4)} and says "
                  f"{row.group(1)} {row.group(2)}")

    # ---- take it away: after this no login may start it
    out = shell(g, f"ctl loginitem remove {APP}", 4.0)
    check("no longer opens" in out, "remove takes the item away", out[-80:])
    out = counted(g, "ls /root/Library/LaunchAgents | wc -l", "files")
    check("files 0" in out, "the file goes with it", out[-60:])
    check(logged_out(g), "root logged out after the remove")
    check(logged_in(g), "root logged in a third time")
    time.sleep(12)
    stopped = lines_in(g, MARK)
    check(stopped == again, "and the third login started nothing",
          f"{stopped} lines, the same {again} as before")

    # ---- an item whose app has gone must not hold up a login
    plist = f"/root/Library/LaunchAgents/{LABEL}.gone.plist"
    write_plist(g, plist, f"{LABEL}.gone", [f"<key>Program</key><string>{GONE}</string>"])
    check(logged_out(g), "root logged out with an item pointing at nothing")
    check(logged_in(g), "and the login still happened")
    out = shell(g, "grep -i 'Could not start' /var/log/system.log | tail -1", 3.0)
    print("  note  what the log says about the item with no app behind it: " + out[-110:])
    out = counted(g, "ps ax | grep -c '[g]one-app'", "processes")
    check("processes 0" in out, "nothing was started for it", out[-60:])
    shell(g, f"rm -f {plist}", 1.0)

    # ---- an app that dies at once: it may run, and it must not be started over
    # and over. The count is taken twice, 25 seconds apart: what is being claimed
    # is that the number stops, not what it is.
    crash = f"/root/Library/LaunchAgents/{LABEL}.crash.plist"
    write_plist(g, crash, f"{LABEL}.crash",
                [f"<key>ProgramArguments</key><array><string>{APP}</string>"
                 f"<string>crash</string><string>{CRASH}</string></array>"])
    shell(g, f"rm -f {CRASH}", 1.0)
    check(logged_out(g), "root logged out to test the app that dies")
    check(logged_in(g), "root logged in on it")
    time.sleep(12)
    first = lines_in(g, CRASH)
    time.sleep(25)
    after = lines_in(g, CRASH)
    check(first >= 1 and after == first, "it ran, and was not started again and again",
          f"{first} lines, and still {after} twenty-five seconds later, with no login between")
    shell(g, f"rm -f {crash}", 1.0)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("stick", nargs="?", default="build/wyse/stage3-stick.img")
    ap.add_argument("--work", default=None)
    ap.add_argument("--quiet", action="store_true")
    ap.add_argument("--selftest", action="store_true")
    a = ap.parse_args()
    if a.selftest:
        print("wyse-loginitem-test: no canned transcript; this one can only be run")
        return 2
    if not os.path.exists(a.stick):
        sys.exit(f"wyse-loginitem-test: no such stick: {a.stick}")
    work = a.work or tempfile.mkdtemp(prefix="wyse-loginitem-")
    os.makedirs(work, exist_ok=True)
    a.limit = 1500.0
    g = ia.boot(work, "loginitem", a, stick_boot=True, stick_path=os.path.abspath(a.stick), snap=True)
    it = ia.Installer(g, "loginitem")
    try:
        run(g, it)
    finally:
        g.hard_kill()
    failed = sum(1 for ok, _, _ in rows if not ok)
    print("")
    print(f"summary: {len(rows) - failed} ok, {failed} FAIL")
    if not a.work:
        shutil.rmtree(work, ignore_errors=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
