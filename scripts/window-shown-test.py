#!/usr/bin/env python3
"""What an app costs when nobody can see its window, on the Dell.

usage: python3 -I scripts/window-shown-test.py [--gif NAME] [--clock APP]
        [--activity APP] [--soak SECONDS] [--shots DIR] [--keep-work] -- @QEMU@

Run it through scripts/wyse-run.py the same way `make test-gifplay` runs its own
test, which this file borrows its whole guest harness from
(scripts/preview-gif-test.py): the serial console for shell commands and for
/proc, the monitor for keys and screenshots, and no number taken off a picture.

  python3 -I scripts/wyse-run.py --label shown --prod-kernel \\
      --cpio-cmd 'python3 -I scripts/mkcpio.py build/shown.cpio apps=build/gif/apps \\
          docs=@build/gif/pictures system=build/system sysapps=build/sysapps daemons=build/daemons' \\
      --cpio build/shown.cpio -- python3 -I scripts/window-shown-test.py @QEMU@

Everything here is done with keystrokes, because no USB mouse binds on this QEMU
setup. That is enough: Cmd-Tab is the desktop's own app switch, and switching to an
app whose only window is minimised is what brings it back, so the round trip a dock
tile would make is made without one. Cmd-M minimises, Cmd-Q ends.

The four states the brief asks for are measured for Preview — in front, behind
another window, minimised, restored — and the two for the timer apps, shown and
minimised. The GIF is played the whole time, so a number that goes to nothing while
the window is behind another one says the animation stopped, which is the fault this
change exists to fix.
"""
import argparse
import importlib.util
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("gifrun", os.path.join(HERE, "preview-gif-test.py"))
gifrun = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gifrun)

GIF_DIR = gifrun.GIF_DIR
BOOT_TIMEOUT = 900


class Fail(RuntimeError):
    pass


class Guest(gifrun.Guest):
    """The harness from the GIF test, saying whose run it is."""

    def say(self, line):
        print(f"window-shown: {line}", flush=True)
        self.report.append(line)


def manifest():
    """What the test pictures are, as the generator wrote it down: how big, how many
    frames, how long each frame is held."""
    path = os.path.join(os.path.dirname(HERE), "build", "gif", "pictures", "manifest.json")
    try:
        rows = json.load(open(path))
        return {e["name"]: (e["w"], e["h"], e["delay"] * 10, e["frames"]) for e in rows}
    except (OSError, ValueError, KeyError) as why:
        print(f"window-shown: the manifest is not readable ({why})", flush=True)
        return {}


def app(g, path, note, seconds):
    """Start an app from the Terminal and say which process it is. The window the
    server reports is the proof the request landed; a `single` app handed a file
    would answer with a different line, and none of these are."""
    gifrun.in_terminal(g, path, r"opened window \d+ at ", 150)
    time.sleep(1.5)
    name = os.path.basename(path).removesuffix(".app")
    pid = g.pid_of(name)
    # The window that just opened has the focus, whatever it belongs to, so the next
    # command has to ask for the app switch before it is typed.
    g.focused = note
    g.say(f"{note}: process {pid}")
    return pid


def bring_back(g, note):
    """Raise the app under test with the app switch, which un-minimises it and gives it
    the focus. Cmd-Q is only ever sent after this, because keystrokes go to the focused
    window and a minimised one is not it — sending Cmd-Q to the Terminal instead ends the
    shell everything else is typed into."""
    g.chord("meta_l-tab", wait=1.3)
    g.focused = note


def quit_app(g, pid, note):
    """End the app this run started, which the call below has just raised."""
    g.chord("meta_l-q", wait=1.5)
    g.until(rf"desktop: {re.escape(note)}\.app \(process {pid}\) ended", f"maybe {note} is still up", 40)
    g.focused = "terminal"


def preview(g, a, frames):
    """The four states, with the GIF playing through three of them."""
    (w, h, per, n) = frames.get(a.gif, (0, 0, 0, 0))
    pid = gifrun.show(g, f"{GIF_DIR}/{a.gif}", f"the animated file {a.gif}")
    box = gifrun.picture_box(g, f"playing {a.gif}")
    g.shot("a-front")
    (front, wall) = g.soak(pid, a.soak, f"playing {a.gif}, in front, {w}x{h} at {per} ms a frame")
    if per:
        g.say(f"about {front / max(int(wall * 1000 / per), 1):.1f} ms of process CPU for each of the {int(wall * 1000 / per)} frames it drew")

    # Behind another window: the desktop's app switch raises the Terminal over it. The
    # window is still on the screen as far as the desktop is concerned, so this is the
    # state the old EV_FOCUS rule got wrong, and the number below is the whole point.
    g.chord("meta_l-tab", wait=0.9)
    time.sleep(1)
    g.shot("b-behind")
    (behind, _) = g.soak(pid, a.soak, "the same GIF, behind the Terminal")
    g.say(f"behind another window it cost {behind:.1f} ms against {front:.1f} ms in front"
          + (": it went on playing." if behind > max(5.0, 0.5 * front) else ": it stopped, which is the fault."))

    # Now the other way round: out of sight, which has to cost nothing at all.
    g.chord("meta_l-tab", wait=0.9)
    time.sleep(0.6)
    g.chord("meta_l-m", wait=1.4)
    g.shot("c-minimised")
    (quiet, _) = g.soak(pid, a.soak, "minimised, nobody watching")
    g.say(f"minimised it cost {quiet:.1f} ms, and the process is still there to be measured"
          + ("." if quiet < max(5.0, 0.05 * front) else ", which is more than an unseen window should cost"))

    # And back: switching to an app whose only window is minimised is what the desktop
    # does a dock tile's job, and the animation has to come back with the window.
    g.chord("meta_l-tab", wait=1.4)
    time.sleep(1)
    g.shot("d-restored")
    (again, _) = g.soak(pid, a.soak, "restored by the app switch")
    g.say(f"restored it costs {again:.1f} ms, against {front:.1f} ms before it was hidden"
          + (": the picture is moving again." if again > max(5.0, 0.5 * front) else ": it did not start again."))
    # Hide, which takes the app's windows off the screen without ending the process. It
    # is a different arm of the same answer to the one above, and it has to cost the same
    # nothing, since the reason for the message is that nothing can be seen.
    g.chord("meta_l-h", wait=1.4)
    g.shot("e-hidden")
    (concealed, _) = g.soak(pid, a.soak, "hidden by Cmd-H")
    g.say(f"hidden it cost {concealed:.1f} ms, against {quiet:.1f} ms minimised")
    # And back: the app switch reveals what Hide took away.
    g.chord("meta_l-tab", wait=1.4)
    time.sleep(1)
    (brought, _) = g.soak(pid, a.soak, "revealed by the app switch")
    g.say(f"revealed it costs {brought:.1f} ms"
          + (": the picture is moving again." if brought > max(5.0, 0.5 * front) else ": it did not come back."))
    # End Preview here. With three apps on the screen the app switch is not a reliable
    # way back to the Terminal, and every step below types into the Terminal.
    g.chord("meta_l-q", wait=1.5)
    g.until(r"desktop: preview\.app \(process \d+\) ended", "maybe Preview is still up", 40)
    g.focused = "terminal"
    return (front, behind, quiet, again, concealed, brought)


def timer_app(g, path, note, a):
    """An app that draws on a timer: what it costs with the window up, and what it
    costs minimised, when the timer has nothing to draw."""
    pid = app(g, path, note, a.soak)
    g.shot(f"{note}-shown")
    (shown, _) = g.soak(pid, a.soak, f"{note}, shown")
    g.chord("meta_l-m", wait=1.4)
    g.shot(f"{note}-minimised")
    (quiet, _) = g.soak(pid, a.soak, f"{note}, minimised")
    bring_back(g, note)
    quit_app(g, pid, note)
    if shown < 1.0:
        g.say(f"note: {note} cost nothing even when shown, so its hidden number proves nothing")
    elif quiet > shown * 0.25 and quiet > 10.0:
        # Raised through main's caller, which keeps going over the apps: one app that
        # ignores the event is a finding, not a reason to stop measuring the others.
        raise Fail(f"{note} went on working while its window was out of sight: "
                   f"{quiet:.1f} ms hidden against {shown:.1f} ms shown")
    return (shown, quiet)


def check_preview(front, behind, quiet, again, concealed, brought, soak):
    """The four numbers are the claim of the whole change, so the run is failed by them.
    The bounds are ratios of the playing number, since that is the thing being compared;
    the absolute ones are what nothing at all would certainly be under."""
    if front < 200.0:
        raise Fail(f"Preview did not play in front at all ({front:.1f} ms in {soak:.0f} s), so the rest proves nothing")
    if behind < 0.5 * front:
        raise Fail(f"a GIF behind another window stopped: {behind:.1f} ms against {front:.1f} ms in front")
    if quiet > front * 0.05 or quiet > 5.0:
        raise Fail(f"an unseen Preview kept drawing: {quiet:.1f} ms of process CPU while minimised")
    if again < 0.5 * front:
        raise Fail(f"the GIF did not start again when the window came back: {again:.1f} ms")
    if concealed > front * 0.05 or concealed > 5.0:
        raise Fail(f"an app hidden with Cmd-H went on drawing: {concealed:.1f} ms of process CPU")
    if brought < 0.5 * front:
        raise Fail(f"the GIF did not start again after Hide was undone: {brought:.1f} ms")


def alarm_while_hidden(g, a):
    """Arm an alarm, put Clock out of sight, and see whether it still goes off.

    Clock keeps its alarms in `~/Library/Preferences/Clock.conf`, one line each, so the
    console can arm one without a pointer, and the minute it will fire on is worked out
    the way the app works it out: the guest's clock plus the offset the desktop publishes
    in /proc/bramble/desktop.

    What is checked is that it rang, and how late. An app run from the Terminal talks to
    the Terminal's own pty, which is not this console, so Clock is run here with its
    output into a file, and the file is read back after the fact. That means the console
    is busy with Clock for the wait, so the window is put out of sight with a key and
    proved gone by a pair of screenshots rather than by /proc, and the app is ended with
    Ctrl-C, which is also what flushes the log.
    """
    tz = 0
    for line in g.ask("cat /proc/bramble/desktop", "the desktop publishes nothing").split("\n"):
        if line.startswith("tz_minutes="):
            tz = int(line.split("=", 1)[1].strip() or 0)
    utc = int(g.ask("date +%s", "the guest has no clock").strip().split()[0])
    # A ring a few seconds ahead would go off before the window is out of sight, which is
    # the thing being tested, so such an alarm waits for the minute after that one.
    fire = (utc + tz * 60) // 60 * 60 + 60 - tz * 60
    if fire - utc < 25:
        fire += 60
    (hh, mm) = (fire // 3600 % 24, fire // 60 % 60)
    # Clock reads its alarms out of a file under the home it was started with, which is
    # the home of the shell that starts it, so the shell is asked rather than guessed.
    home = g.ask("echo ${HOME:-/root}", "the shell has no home").split()[-1]
    conf = home.rstrip("/") + "/Library/Preferences/Clock.conf"
    log = "/tmp/shown-clock.log"
    g.say(f"the alarm file is {conf}")
    g.ask(f"mkdir -p {os.path.dirname(conf)}; printf 'h24=1\\ntab=0\\ntimer=300\\nalarm={hh:02d}:{mm:02d};1;0;0;shown-test\\n' > {conf}; rm -f {log}; cat {conf}", "the alarm could not be armed")
    g.say(f"alarm armed for {hh:02d}:{mm:02d} local, {fire - utc} s away, with the window to be minimised")
    g.send_line(f"{a.clock} > {log}")
    time.sleep(7)
    before = g.shot("e-clock-shown")
    g.chord("meta_l-m", wait=1.6)
    after = g.shot("f-clock-minimised")
    (moved, _) = gifrun.changed(before, after, (0, 24, before[0] - 2, before[1]))
    g.say(f"the screen changed in {moved} samples when Clock was minimised"
          + (", which is the window going away" if moved > 2000 else ", which is too little to be a window closing"))
    g.pump(max(4.0, (fire - utc) - 4.0))
    g.send_line("\x03")
    g.pump(6)
    late = int(g.ask("date +%s", "the guest clock went away").strip().split()[0]) - fire
    text = g.ask(f"cat {log}; echo end-of-log", "the log could not be read back")
    rang = [ln for ln in text.split("\n") if "ringing" in ln]
    if not rang:
        raise Fail(f"the alarm for {hh:02d}:{mm:02d} did not ring while Clock was out of sight; the log said: {text[:200]!r}")
    g.say(f"the alarm rang, said {rang[0].strip()!r}, {late} s at the latest after its minute, with the window minimised")
    g.focused = "terminal"
    return late


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gif", default="gif-8-320x240-10fps.gif")
    ap.add_argument("--preview", default="/Applications/preview.app")
    ap.add_argument("--clock", default="/Applications/clock.app")
    ap.add_argument("--activity", default="/System/Applications/activity.app")
    ap.add_argument("--sysinfo", default="/System/Applications/sysinfo.app")
    ap.add_argument("--glance", default="/System/Applications/glance.app")
    ap.add_argument("--skip", default="glance", help="what not to run this time: preview, clock, activity, sysinfo, glance")
    ap.add_argument("--alarm", action="store_true", help="also arm a Clock alarm, minimise the window and wait for it to ring. Off by default: it cannot pass here, because an app run from this console does not send its output to it, so there is nothing to read back")
    ap.add_argument("--soak", type=float, default=6.0)
    ap.add_argument("--shots", default="build/shown/shots")
    ap.add_argument("--limit", type=float, default=1000)
    ap.add_argument("--keep-work", action="store_true")
    argv = sys.argv[1:]
    (opts, qemu) = (argv[:argv.index("--")], argv[argv.index("--") + 1:]) if "--" in argv else (argv, [])
    a = ap.parse_args(opts)
    if not qemu or qemu[0].endswith(".py"):
        sys.exit(__doc__)
    os.makedirs(a.shots, exist_ok=True)
    frames = manifest()
    work = os.path.join(a.shots, "..", "work")
    os.makedirs(work, exist_ok=True)
    g = Guest(qemu, work, os.path.abspath(a.shots), a.limit)
    g.say(f"booting {qemu[0]} {' '.join(qemu[1:])[:200]}")
    g.connect()
    rc = 1
    skip = {s.strip() for s in a.skip.split(",") if s.strip()}
    try:
        gifrun.boot(g)
        if "preview" in skip:
            (front, behind, quiet, again, concealed, brought, empty) = (0.0,) * 7
            g.say("Preview was skipped, so its four states are not in this run")
        else:
            (front, behind, quiet, again, concealed, brought) = preview(g, a, frames)
        # The four numbers are the claim, so they are checked and not only printed.
        if "preview" not in skip:
            check_preview(front, behind, quiet, again, concealed, brought, a.soak)
        out = {}
        bad = []
        for (key, path, label) in (("clock", a.clock, "Clock"), ("activity", a.activity, "Activity"),
                                   ("sysinfo", a.sysinfo, "System Information"), ("glance", a.glance, "Glance")):
            if key in skip:
                continue
            try:
                out[label] = timer_app(g, path, key, a)
            except (RuntimeError, AssertionError) as why:
                # One app that cannot be measured is a finding, not a reason to stop.
                g.say(f"{label}: could not be measured this run ({why})")
                out[label] = None
                bad.append(str(why))
        clock, activity = out.get("Clock"), out.get("Activity")
        late = None
        if a.alarm and (clock is not None or "clock" in skip):
            try:
                late = alarm_while_hidden(g, a)
            except (RuntimeError, AssertionError) as why:
                g.say(f"the alarm could not be tested ({why})")
                bad.append(f"the alarm while Clock was hidden: {why}")
        sysinfo, glance = out.get("System Information"), out.get("Glance")
        if "preview" not in skip:
            gifrun.show(g, "", "Preview, empty, at the end")
            (empty, _) = g.soak(g.pid, a.soak, "an empty Preview window")
        if "preview" not in skip:
            g.say(f"summary over {a.soak:.0f} s each: Preview in front {front:.1f} ms, behind another window {behind:.1f} ms, "
                  f"minimised {quiet:.1f} ms, restored {again:.1f} ms, hidden {concealed:.1f} ms, "
                  f"revealed {brought:.1f} ms, and empty {empty:.1f} ms")
        if late is not None:
            g.say("an alarm in Clock still went off with the window minimised, "
                  + (f"{late} s after the minute it was set for." if 0 <= late <= 3 else f"{late} s after the minute it was set for, which is later than it should be."))
        for (name, pair) in out.items():
            if pair:
                g.say(f"{name}: {pair[0]:.1f} ms of process CPU shown, {pair[1]:.1f} ms minimised, in {a.soak:.0f} s each")
        if bad:
            raise Fail("; ".join(bad))
        g.ask("echo the-console-is-free", "the console stopped answering")
        g.send_line("poweroff")
        g.pump(30)
        rc = 0
    except (RuntimeError, AssertionError, IndexError) as why:
        g.say(f"FAILED: {why}")
        try:
            import shutil
            shutil.copy(g.serial, os.path.join(a.shots, "serial.log"))
        except OSError:
            pass
        g.report.append("==== last of the console ====\n" + g.text[-4000:])
    finally:
        with open(os.path.join(a.shots, "report.txt"), "w") as f:
            f.write("\n".join(g.report) + "\n")
        g.log.close()
        try:
            g.proc.terminate()
            g.proc.wait(10)
        except Exception:
            g.proc.kill()
        if not a.keep_work:
            import shutil
            shutil.rmtree(work, ignore_errors=True)
    return rc


if __name__ == "__main__":
    sys.exit(main())
