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

W, H = pt.WIDTH, pt.HEIGHT
APP = "/Applications/kiosktest.app"
WL_APP = "/Applications/wlkiosk.app"
WL_TITLE = "Kiosk Wayland Test"
ORANGE = (230, 120, 20)
CRASH = "/tmp/kiosk-crash"
GREEN = (20, 160, 90)
EDGES = [(2, 2), (W // 2, 3), (W - 3, 2), (100, 12), (2, H - 3), (W // 2, H - 4), (W - 3, H - 3), (W // 2, H - 30), (300, 250), (W - 300, H - 250)]
ARGS = "[hello] [two words] [crash-file=/tmp/kiosk-crash]"


def near(p, want, slack=14):
    return any(all(abs(a - b) <= slack for a, b in zip(p, w)) for w in (want, want[::-1]))


def shot(g, name):
    path = os.path.join(g.tmp, name + ".ppm")
    if os.path.exists(path):
        os.remove(path)
    g.send(f"screendump {path}", 0.3)
    for _ in range(60):
        if os.path.exists(path) and os.path.getsize(path) >= W * H * 3:
            break
        g.pump(None, 0.1)
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    if os.environ.get("BRAMBLE_SHOTS"):
        shutil.copy(path, os.path.join(os.environ["BRAMBLE_SHOTS"], f"kiosk-{g.mode}-{name}.ppm"))
    w, body = int(m[1]), data[m.end():]
    return lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def app_fills(g, name, why, colour=GREEN):
    for _ in range(10):
        px = shot(g, name)
        bad = [(x, y, px(x, y)) for x, y in EDGES if not near(px(x, y), colour)]
        if not bad:
            return
        g.pump(None, 0.5)
    raise AssertionError(f"{why}: the app does not fill the screen; not its colour at {bad}")


def black(g, name, why, logo):
    px = shot(g, name)
    lit = [(x, y, px(x, y)) for x, y in EDGES if sum(px(x, y)) > 30]
    if lit:
        raise AssertionError(f"{why}: the screen is not black at {lit}")
    white = sum(1 for x in range(W // 2 - 40, W // 2 + 40, 4) for y in range(H // 2 - 80, H // 2, 4) if sum(px(x, y)) > 600)
    if logo and white < 20:
        raise AssertionError(f"{why}: no white logo in the middle ({white} white points)")
    if not logo and white:
        raise AssertionError(f"{why}: the picture is not off ({white} white points)")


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


def seen(g, since, text, why, seconds=20):
    end = time.time() + seconds
    while text.encode() not in g.out[since:]:
        if time.time() > end:
            raise AssertionError(f"{why}: did not see {text!r}")
        g.pump(None, 0.2)
    g.mark = max(g.mark, g.out.index(text.encode(), since) + len(text))


def absent(g, since, texts, why):
    for t in texts:
        if t.encode() in g.out[since:]:
            raise AssertionError(f"{why}: saw {t!r}")


def run(g, command, want, why, seconds=20):
    g.mark = len(g.out)
    g.serial(command + "\n")
    g.expect(want, why, seconds)


def login(g):
    g.expect("desktop: ", "the desktop did not start", 120)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "the desktop login failed")
    g.pump(None, 1.0)


def settings_users(g):
    dock = [int(v) for v in last(g, r"desktop: dock at ([\d ]+)").split()]
    g.click(dock[5], dock[-1])
    g.expect("desktop: System Settings opened", "System Settings did not open")
    g.expect("settings: panes at ", "System Settings did not draw its panes")
    g.pump(None, 0.8)
    fx, fy, fw, fh = numbers(g, r"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)")
    content = int(last(g, r"settings: content \d+x(\d+)"))
    top = fy + fh - content
    panes = [int(v) for v in last(g, r"settings: panes at ([\d ]+)").split()]
    g.click(fx + panes[0], top + panes[-2])
    g.expect("settings: pane Users & Groups", "the Users & Groups pane did not open")
    g.expect("settings: kiosk switch at ", "the Users & Groups pane has no Kiosk Mode switch")
    return fx, top, content


def spot(g, where, name, why):
    fx, top, content = where
    for _ in range(30):
        spots = re.findall(rf"settings: kiosk {re.escape(name)} at (\d+) (-?\d+)".encode(), g.out)
        if not spots:
            g.pump(None, 0.5)
            continue
        x, y = int(spots[-1][0]), int(spots[-1][1])
        if 70 < y < content - 20:
            return fx + x, top + y
        g.send(f"mouse_move {fx + 400 - g.pos[0]} {top + content // 2 - g.pos[1]}", 0.2)
        g.pos = (fx + 400, top + content // 2)
        for _ in range(min(10, (abs(y - content // 2) + 35) // 36)):
            g.send(f"mouse_move 0 0 {-1 if y >= content - 20 else 1}", 0.1)
        g.pump(None, 0.8)
    raise AssertionError(f"{why}: System Settings did not show the kiosk {name}")


def click(g, where, name, why):
    x, y = spot(g, where, name, why)
    g.click(x, y)


def app_pid(g, name="kiosktest"):
    g.mark = len(g.out)
    g.serial("ps aux; echo ps-done\n")
    g.expect("\nps-done", "ps did not finish")
    rows = [l for l in g.out[g.mark - 4000:g.mark].decode(errors="replace").splitlines() if name in l and "grep" not in l and "ps aux" not in l]
    if not rows:
        raise AssertionError(f"ps does not list {name}")
    return int(rows[-1].split()[1])


def on_screen(g, why, seconds=40):
    g.expect("kiosk: Kiosk Test is on the screen (1280x720", why, seconds)


def enable(g, results):
    login(g)
    g.shell()
    run(g, "kioskctl", "Kiosk mode: off", "kioskctl does not show kiosk mode off on a new card")
    run(g, "kioskctl apps", f"Kiosk Test\t{APP}", "kioskctl apps does not list the test app")
    g.expect(f"{WL_TITLE}\t{WL_APP}", "kioskctl apps does not list the Wayland test app")
    run(g, "kioskctl on", "Kiosk mode can't be turned on: no app is chosen.", "kiosk mode turned on with no app")
    where = settings_users(g)
    last(g, r"settings: kiosk on 0 app none user none screen 1 active 0 pending 0")
    click(g, where, "switch", "turning kiosk mode on")
    x, y = spot(g, where, "pick Kiosk Test", "the app choices after the switch")
    g.click(x, y)
    g.expect("settings: kiosk password at ", "no password field after the change")
    g.pump(None, 0.5)
    shot(g, "settings")
    g.type("wrong\n")
    g.expect("settings: kiosk note (refused): That is not your password.", "a wrong password was not refused")
    g.pump(None, 2.5)
    g.type("root\n")
    g.expect("kiosk: settings changed by root: on, app Kiosk Test, user root, screen kept on", "the kernel did not take the change")
    g.expect("settings: kiosk note (done): Kiosk mode is on: Kiosk Test as root. It takes effect at the next start.", "System Settings did not say kiosk mode is on")
    results.append("System Settings turns kiosk mode on with the test app after a wrong and then the right admin password")
    run(g, 'kioskctl args hello "two words" crash-file=/tmp/kiosk-crash', "Kiosk mode is on: Kiosk Test as root. It takes effect at the next start.", "kioskctl args failed")
    run(g, "kioskctl", "Arguments: hello 'two words' crash-file=/tmp/kiosk-crash", "kioskctl does not show the arguments")
    g.expect("Changes take effect at the next start.", "kioskctl does not say the change waits for a restart")
    results.append("kioskctl sets the arguments")
    click(g, where, "restart", "Restart Now")
    g.expect("kiosk: root restarts the computer from System Settings", "Restart Now did not restart")
    g.expect("shutdown: restarting", "the restart did not begin")
    results.append("Restart Now restarts")


def kiosk_boot(g, results, screen):
    g.expect(f"kiosk: starts Kiosk Test ({APP}) as root with {screen}", "kiosk mode was not read from the card at boot", 120)
    since = g.mark
    g.expect("kiosk: root logged in automatically", "the kiosk user was not logged in")
    g.expect("kiosk: root runs Kiosk Test full screen with hello two words crash-file=/tmp/kiosk-crash", "the window server did not start kiosk mode")
    g.expect(f"kiosktest: started with 3 arguments: {ARGS}", "the app did not get its arguments")
    on_screen(g, "the app did not come up")
    absent(g, since, ["desktop: root logged in", "desktop: dock at", "settings.app: "], "kiosk boot")
    g.pos = (W // 2, H // 2)
    return since


def kiosk_checks(g, results):
    since = kiosk_boot(g, results, "the screen kept on")
    results.append("the next start logs in root without a login window and starts the app with its arguments")
    seen(g, since, "kiosk: pointer hidden", "the pointer was not hidden", 10)
    app_fills(g, "app", "kiosk start")
    results.append("the app fills the screen with no menu bar or Dock")
    g.mark = len(g.out)
    g.click(W // 2 + 100, H // 2 + 50)
    g.expect("kiosk: pointer shown", "moving the mouse did not show the pointer")
    g.expect(f"kiosktest: click 1 at {W // 2 + 100} {H // 2 + 50}", "a click did not reach the app at screen coordinates")
    g.expect("kiosk: pointer hidden", "the pointer was not hidden again", 10)
    results.append("the pointer hides after 3 s, comes back on movement, and clicks reach the app")
    for key in ("meta_l-q", "meta_l-w", "meta_l-tab", "meta_l-spc", "meta_l-m", "meta_l-shift-q", "meta_l-comma"):
        g.send(f"sendkey {key}", 0.4)
    g.pump(None, 1.5)
    absent(g, since, ["kiosk: Kiosk Test ended", "kiosktest: asked to close", "desktop: root logged out", "launchpad: ", "desktop: System Settings opened"], "blocked shortcuts")
    results.append("Cmd-Q, Cmd-W, Cmd-Tab, Cmd-Space, Cmd-M, log out and Cmd-, do nothing")
    g.shell()
    pid = app_pid(g)
    run(g, f"kill -9 {pid}", "force quitting kiosktest", "kill -9 did not reach the app")
    g.expect("kiosk: Kiosk Test ended with status", "the window server did not see the app end")
    g.expect("kiosk: started Kiosk Test (process", "the app was not started again")
    on_screen(g, "the app did not come back after kill -9")
    app_fills(g, "after-kill", "after kill -9")
    results.append(f"kill -9 {pid} brings the app back")
    run(g, f"touch {CRASH}; echo armed", "armed", "touch failed")
    run(g, f"kill -9 {app_pid(g)}", "force quitting kiosktest", "the second kill did not reach the app")
    g.expect(f"kiosktest: {CRASH} exists; crashing", "the app did not crash")
    g.expect("; showing the restarting screen", "repeated crashes did not show the restarting screen", 40)
    g.pump(None, 1.0)
    black(g, "restarting", "the restarting screen", True)
    run(g, f"rm {CRASH}; echo disarmed", "disarmed", "rm failed")
    on_screen(g, "the app did not come back after the crashes stopped", 90)
    app_fills(g, "recovered", "after the crashes")
    delays = [float(v) for v in re.findall(rb"starting it again in ([\d.]+) s", g.out[since:])]
    if len(delays) < 3 or any(b <= a for a, b in zip(delays, delays[1:])):
        raise AssertionError(f"the restarts did not back off: {delays}")
    results.append(f"repeated crashes show a black restarting screen with the logo, back off ({', '.join(f'{d:g}' for d in delays)} s) and recover")
    quiet = len(g.out)
    g.pump(None, 14.0)
    app_fills(g, "idle", "after 14 s without input")
    absent(g, quiet, ["kiosk: picture off"], "screen kept on")
    results.append("no blanking after 14 s idle")
    g.send("sendkey ctrl-alt-meta_l-k", 0.6)
    g.expect("kiosk: asking for an administrator's password to leave kiosk mode", "Control-Option-Command-K did not ask for a password")
    g.pump(None, 0.8)
    px = shot(g, "prompt")
    if not near(px(2, 2), GREEN) or near(px(W // 2, H // 2 - H // 10), GREEN):
        raise AssertionError("the password prompt is not drawn over the app")
    g.type("nope\n")
    g.expect("kiosk: leaving kiosk mode was refused", "a wrong password was not refused")
    absent(g, quiet, ["desktop: dock at"], "a wrong password")
    g.pump(None, 2.5)
    g.type("root\n")
    g.expect("kiosk: root left kiosk mode until the next start", "the kernel did not let root out")
    g.expect("desktop: root logged in", "the desktop did not open")
    g.expect("desktop: dock at", "the Dock was not drawn")
    g.pump(None, 2.0)
    px = shot(g, "escaped")
    if near(px(W // 2, 10), GREEN) or near(px(W // 2, H - 10), GREEN):
        raise AssertionError("the desktop does not show a menu bar and Dock after leaving kiosk mode")
    results.append("Control-Option-Command-K and an admin password give the normal desktop for the session")
    run(g, "kioskctl", "This start: left for this session by root", "kioskctl does not show the session left kiosk mode")
    run(g, "kioskctl screen off 5", "It takes effect at the next start.", "kioskctl screen off failed")
    run(g, "reboot", "shutdown: restarting", "reboot did not start")


def sleep_checks(g, results):
    since = kiosk_boot(g, results, "the picture off after 5 s without input")
    seen(g, since, "kiosk: picture off after 5 s without input", "the picture did not turn off", 20)
    g.pump(None, 0.5)
    black(g, "asleep", "picture off", False)
    g.send("mouse_move 20 0", 0.5)
    g.expect("kiosk: picture back on", "moving the mouse did not turn the picture on")
    app_fills(g, "awake", "after waking")
    results.append("with the screen setting off, the picture goes black after the idle time and comes back on input")
    g.shell()
    run(g, f"kioskctl screen on; kioskctl app {WL_TITLE}", f"Kiosk mode is on: {WL_TITLE} as root.", "kioskctl could not choose the Wayland app")
    run(g, 'kioskctl args https://example.org/board "two words"', f"Kiosk mode is on: {WL_TITLE} as root.", "kioskctl args failed for the Wayland app")
    run(g, "kioskctl", f"App: {WL_TITLE} ({WL_APP}), a Wayland client shown through the Wayland bridge", "kioskctl does not show the Wayland app")
    run(g, "reboot", "shutdown: restarting", "reboot did not start")


def wayland_checks(g, results):
    g.expect(f"kiosk: starts {WL_TITLE} ({WL_APP}) through the Wayland bridge as root with the screen kept on", "the Wayland app was not read from the card at boot", 120)
    since = g.mark
    g.expect("kiosk: root logged in automatically", "the kiosk user was not logged in")
    g.expect(f"kiosk: root runs {WL_TITLE} full screen through the Wayland bridge with https://example.org/board two words", "the window server did not start kiosk mode for the Wayland app")
    seen(g, since, f"kiosk: started the Wayland bridge for {WL_TITLE} (process", "the window server did not start the Wayland bridge")
    seen(g, since, "kiosk: the Wayland bridge is listening after", "the bridge's socket was not seen")
    seen(g, since, f"kiosk: started {WL_TITLE} (process", "the Wayland app was not started")
    seen(g, since, "wlkiosk: started with 2 arguments: [https://example.org/board] [two words]", "the Wayland app did not get its arguments")
    seen(g, since, "wlkiosk: connected to the Wayland display", "the Wayland app did not reach the bridge", 60)
    seen(g, since, f"wlkiosk: drew {W}x{H}", "the bridge did not give the Wayland app the whole screen", 60)
    seen(g, since, f"kiosk: {WL_TITLE} is on the screen ({W}x{H}", "the Wayland app did not come up", 60)
    absent(g, since, ["desktop: root logged in", "desktop: dock at", "desktop: Terminal opened", "in a terminal", "wlkiosk: cannot connect"], "Wayland kiosk boot")
    g.pos = (W // 2, H // 2)
    app_fills(g, "wayland", "the Wayland app", ORANGE)
    results.append("a Wayland client chosen with kioskctl starts with its arguments through the Wayland bridge, with no Terminal window, and fills the screen with no menu bar or Dock")
    g.mark = len(g.out)
    g.click(W // 2 + 100, H // 2 + 50)
    x, y = numbers(g, r"wlkiosk: click 272 at (\d+) (\d+)")
    if abs(x - (W // 2 + 100)) > 2 or abs(y - (H // 2 + 50)) > 2:
        raise AssertionError(f"a click at {W // 2 + 100} {H // 2 + 50} reached the Wayland app at {x} {y}")
    g.shell()
    run(g, f"kill -9 {app_pid(g, 'wlkiosk')}", "desktop: wlkiosk.app (process", "kill -9 did not reach the Wayland app")
    g.expect(f"kiosk: {WL_TITLE} ended with status", "the window server did not see the Wayland app end")
    g.expect(f"kiosk: started {WL_TITLE} (process", "the Wayland app was not started again")
    g.expect(f"kiosk: {WL_TITLE} is on the screen ({W}x{H}", "the Wayland app did not come back after kill -9", 60)
    app_fills(g, "wayland-after-kill", "the Wayland app after kill -9", ORANGE)
    mark = len(g.out)
    run(g, f"kill -9 {app_pid(g, 'wayland')}", "force quitting wayland.app", "kill -9 did not reach the bridge")
    seen(g, mark, "kiosk: the Wayland bridge ended with status", "the window server did not see the bridge end")
    seen(g, mark, f"kiosk: {WL_TITLE} ended with status", "the Wayland app did not end with its bridge")
    seen(g, mark, f"kiosk: started the Wayland bridge for {WL_TITLE} (process", "the bridge was not started again")
    seen(g, mark, f"wlkiosk: drew {W}x{H}", "the Wayland app did not come back on the new bridge", 90)
    seen(g, mark, f"kiosk: {WL_TITLE} is on the screen ({W}x{H}", "the Wayland app is not on the screen after the bridge restarted", 60)
    app_fills(g, "wayland-new-bridge", "the Wayland app on the new bridge", ORANGE)
    results.append("kill -9 of the Wayland app brings it back, and kill -9 of the bridge restarts both")
    run(g, "poweroff", "System halted", "poweroff did not halt", 60)


def skipped(g, results):
    g.expect("kiosk: on, but skipped for this boot (kiosk=off in cmdline.txt)", "kiosk=off did not skip kiosk mode", 120)
    login(g)
    results.append("kiosk=off on the command line gives the normal login window")
    where = settings_users(g)
    click(g, where, "switch", "turning kiosk mode off")
    g.expect("settings: kiosk password at ", "no password field after the change")
    g.pump(None, 0.5)
    g.type("root\n")
    g.expect("kiosk: settings changed by root: off", "the kernel did not turn kiosk mode off")
    g.expect("settings: kiosk note (done): Kiosk mode is off.", "System Settings did not say kiosk mode is off")
    results.append("System Settings turns kiosk mode off")
    g.shell()
    run(g, "poweroff", "System halted", "poweroff did not halt", 60)


def normal(g, results):
    g.expect("kiosk: off", "the kiosk setting was not read as off", 120)
    since = g.mark
    login(g)
    g.expect("desktop: dock at", "the Dock was not drawn")
    absent(g, since, ["kiosk: starts", "kiosk: root logged in automatically"], "kiosk mode off")
    results.append("the next start shows the normal login window")
    g.shell()
    run(g, "poweroff", "System halted", "poweroff did not halt", 60)


def card_text(tmp, sd):
    part = os.path.join(tmp, "check.img")
    with open(sd, "rb") as f:
        f.seek(pt.START * 512)
        open(part, "wb").write(f.read(pt.SECTORS * 512))
    fsck = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    if fsck.returncode != 0:
        raise AssertionError("fsck_msdos found problems:\n" + fsck.stdout + fsck.stderr)
    mnt = os.path.join(tmp, "mnt")
    os.makedirs(mnt, exist_ok=True)
    subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        return open(os.path.join(mnt, "bramble", "kiosk.txt")).read()
    finally:
        subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
        os.remove(part)


def main():
    mode, qemu = sys.argv[1], sys.argv[2:]
    tmp = tempfile.mkdtemp(prefix="bramble-kiosk-")
    results = []
    try:
        sd = pt.card(tmp)
        for steps, extra in (([enable, kiosk_checks, sleep_checks, wayland_checks], []), ([skipped], ["-append", "kiosk=off"]), ([normal], [])):
            g = pt.Guest(qemu + extra, tmp, sd)
            g.mode = mode
            try:
                for step in steps:
                    step(g, results)
            finally:
                g.close()
        text = card_text(tmp, sd)
        for want in ("kiosk = off", f"app = {WL_APP}", "argument = https://example.org/board", "argument = two words", "user = root", "keep screen on = on"):
            if want not in text.splitlines():
                raise AssertionError(f"bramble/kiosk.txt does not say {want!r}:\n{text}")
        results.append("bramble/kiosk.txt on the card holds the settings and the card is clean")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\nPASS: kiosk ({mode} compositor): " + "; ".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
