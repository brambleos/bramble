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
WIDTH, HEIGHT = 1280, 720
LABEL = "system/com.bramble.windowserver"
PICKS = ["Calculator", "Notes", "Sketch", "Preview"]


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pt = load("persist_test", "persist-test.py")


class Shots:
    def __init__(self, g, tmp):
        self.g = g
        self.tmp = tmp

    def take(self, name):
        path = os.path.join(self.tmp, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
        self.g.send(f"screendump {path}", 0.5)
        for _ in range(100):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            self.g.pump(None, 0.1)
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}")
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        data = open(path, "rb").read()
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
        return int(m[1]), int(m[2]), data[m.end():]


def lum(img, x, y):
    w, _, body = img
    i = (y * w + x) * 3
    return (body[i] * 2 + body[i + 1] * 5 + body[i + 2]) / 8


def patch(img, cx, cy, half):
    return [lum(img, x, y) for y in range(cy - half, cy + half) for x in range(cx - half, cx + half)]


def spread(values):
    mean = sum(values) / len(values)
    return (sum((v - mean) ** 2 for v in values) / len(values)) ** 0.5


def differ(a, b):
    return sum(abs(p - q) for p, q in zip(a, b)) / len(a)


def best_shift(before, after, cx, cy, half, reach):
    want = patch(before, cx, cy, half)
    return min(range(-reach, reach + 1), key=lambda s: differ(want, patch(after, cx + s, cy, half)))


def look(img, area, skip=None):
    x0, y0, x1, y1 = area
    total = edges = n = 0
    for y in range(y0, y1, 2):
        for x in range(x0, x1, 2):
            if skip and skip[0] <= x < skip[2] and skip[1] <= y < skip[3]:
                continue
            here_ = lum(img, x, y)
            total += here_
            edges += abs(here_ - lum(img, x + 1, y)) + abs(here_ - lum(img, x, y + 1)) > 6
            n += 1
    return total / n, 100 * edges / n


class Run:
    def __init__(self, g, tmp):
        self.g = g
        self.shots = Shots(g, tmp)
        self.notes = []

    def wait(self, pattern, why, seconds=30):
        rx = re.compile(pattern.encode())
        end = time.time() + seconds
        while True:
            m = rx.search(self.g.out, self.g.mark)
            if m:
                self.g.mark = m.end()
                return re.match(pattern, m.group(0).decode(errors="replace"))
            if time.time() > end:
                raise AssertionError(f"{why}: did not see {pattern!r}")
            self.g.pump(None, 0.05)

    def absent(self, pattern, since, why):
        if re.search(pattern.encode(), self.g.out[since:]):
            raise AssertionError(why)

    def last(self, pattern):
        found = re.findall(pattern.encode(), self.g.out)
        if not found:
            raise AssertionError(f"no {pattern!r} in the log")
        return found[-1].decode()

    def dock(self):
        return [int(v) for v in self.last(r"desktop: dock at ([\d ]+)").split()]

    def names(self):
        return self.last(r"desktop: dock has ([^\r\n]*)").split("|")

    def go(self, x, y, wait=0.12):
        self.g.send(f"mouse_move {x - self.g.pos[0]} {y - self.g.pos[1]}", wait)
        self.g.pos = (x, y)

    def drag(self, start, end, steps=10, hold=0.0, release=True):
        self.go(*start, 0.3)
        self.g.send("mouse_button 1", 0.25)
        for k in range(1, steps + 1):
            self.go(start[0] + (end[0] - start[0]) * k // steps, start[1] + (end[1] - start[1]) * k // steps, 0.12)
        self.g.pump(None, 0.4 + hold)
        if release:
            self.g.send("mouse_button 0", 0.6)

    def away(self):
        self.go(WIDTH // 2, HEIGHT // 3, 0.3)
        self.g.pump(None, 0.8)

    def click(self, x, y):
        self.go(x, y, 0.3)
        self.g.send("mouse_button 1", 0.12)
        self.g.send("mouse_button 0", 0.5)


def login(r):
    g = r.g
    g.expect("desktop: ", "the desktop did not start", 120)
    g.pump(None, 1.5)
    g.type("root\n")
    r.wait(r"desktop: root logged in", "login failed")
    r.wait(r"terminal: tab 1 opened", "no Terminal window after login")
    g.pump(None, 1.5)
    g.send("mouse_move -3000 -3000", 0.3)
    g.pos = (0, 0)
    g.shell()


def tiles(r):
    m = r.wait(r"launchpad: tiles ([^\r\n]*)", "the Launchpad did not list its tiles")
    found = {}
    for part in m.group(1).split("; "):
        name, at = part.rsplit("@", 1)
        x, y = at.split(",")
        found[name] = (int(x), int(y))
    return found


def desk_icons(r, want):
    end = time.time() + 30
    while time.time() < end:
        line = re.findall(rb"desktop: icons ([^\r\n]*)", r.g.out)
        if line:
            found = {}
            for part in line[-1].decode().split("|"):
                name, at = part.rsplit("@", 1)
                found[name] = [int(v) for v in at.split(",")]
            if all(w in found for w in want):
                return found
        r.g.pump(None, 0.2)
    raise AssertionError(f"the desktop did not show {want} as icons")


def add_from_launchpad(r):
    d = r.dock()
    before_names = r.names()
    unit = d[1] - d[0]
    r.click(d[1], d[-1])
    t = tiles(r)
    r.wait(r"desktop: Launchpad opened", "the Launchpad did not open from the Dock")
    pick = next((p for p in PICKS if p in t and p not in before_names), None)
    if pick is None:
        raise AssertionError(f"no app to add among {sorted(t)}")
    r.g.pump(None, 1.0)
    plain = r.shots.take("dock-launchpad")
    target = ((d[2] + d[3]) // 2, d[-1])
    since = len(r.g.out)
    r.drag(t[pick], target, steps=12, hold=0.6, release=False)
    m = r.wait(r"desktop: dock gap at place (\d+)", "dragging a Launchpad app over the Dock did not open a gap")
    if int(m.group(1)) != 4:
        raise AssertionError(f"the gap opened at place {m.group(1)}, not 4")
    gap = r.shots.take("dock-gap")
    left = best_shift(plain, gap, d[0], d[-1], unit // 4, unit)
    right = best_shift(plain, gap, d[-2], d[-1], unit // 4, unit)
    if abs(left + unit // 2) > 4 or abs(right - unit // 2) > 4:
        raise AssertionError(f"the Dock icons did not part for the gap: Files moved {left} px and the Bin {right} px, expected about {-unit // 2} and {unit // 2}")
    r.notes.append(f"a Launchpad app over the Dock opened a gap (Files moved {left} px, Bin {right} px)")
    r.g.send("mouse_button 0", 0.6)
    r.wait(rf"desktop: added {pick} to the Dock at place 4", f"dropping {pick} on the gap did not add it")
    m = r.wait(rf"desktop: {pick} settled into the Dock in (\d+) frames", "the new icon did not settle into the Dock")
    if int(m.group(1)) < 3:
        raise AssertionError(f"the new icon settled in {m.group(1)} frames, too few to be seen moving")
    r.wait(r"desktop: dock animation \d+ frames", "the Dock animation did not finish")
    names = r.names()
    if names[3] != pick or len(names) != len(before_names) + 1:
        raise AssertionError(f"the Dock has {names} after adding {pick}")
    nd = r.dock()
    r.g.pump(None, 0.5)
    added = r.shots.take("dock-added")
    half = unit // 4
    icons = [patch(added, x, nd[-1], half) for x in nd[:-1]]
    flat = [i for i, p in enumerate(icons) if spread(p) < 6]
    if flat:
        raise AssertionError(f"Dock places {flat} show no icon after the drop")
    if min(differ(icons[3], icons[2]), differ(icons[3], icons[4])) < 8:
        raise AssertionError("the new Dock icon looks the same as its neighbours")
    r.absent(r"launchpad: made folder|launchpad: moved", since, "the Launchpad also took the drop")
    r.notes.append(f"{pick} dropped from the Launchpad settled into place 4 ({len(names)} icons)")
    r.g.send("sendkey esc", 0.8)
    r.wait(r"desktop: Launchpad closed", "Esc did not close the Launchpad")
    return pick


def rearrange(r, pick):
    d = r.dock()
    names = r.names()
    at = names.index(pick)
    to = at + 2
    target = ((d[to] + d[to + 1]) // 2 - (d[1] - d[0]) // 4, d[-1])
    r.drag((d[at], d[-1]), target, steps=10, hold=0.4)
    r.wait(rf"desktop: dragging {pick} in the Dock", "dragging a Dock icon did not lift it")
    r.wait(rf"desktop: moved {pick} to place (\d+) in the Dock", "dropping the Dock icon did not move it")
    r.wait(rf"desktop: {pick} settled into the Dock", "the moved icon did not settle")
    r.away()
    after = r.names()
    want = names[:at] + names[at + 1:to + 1] + [pick] + names[to + 1:]
    if after != want:
        raise AssertionError(f"the Dock order is {after}, expected {want}")
    r.notes.append(f"{pick} dragged along the Dock moved from place {at + 1} to {after.index(pick) + 1}")


def add_from_desktop(r):
    icons = desk_icons(r, ["projects", "notes.txt", "mines.app"])

    def grab(name):
        x, y, w, h = icons[name]
        return x + w // 2, y + h // 3

    d = r.dock()
    target = ((d[-3] + d[-2]) // 2, d[-1])
    r.drag(grab("projects"), target, steps=12, hold=0.4)
    r.wait(r"desktop: added /root/Desktop/projects to the Dock", "dropping a folder from the desktop did not add it")
    r.wait(r"desktop: /root/Desktop/projects settled into the Dock", "the folder did not settle")
    r.away()
    names = r.names()
    if names[-2:] != ["projects", "Bin"]:
        raise AssertionError(f"the folder is not right of the divider: {names}")
    d = r.dock()
    unit = d[1] - d[0]
    r.drag(grab("notes.txt"), (d[-3] + unit * 4 // 10, d[-1]), steps=12, hold=0.4)
    r.wait(r"desktop: added /root/Desktop/notes\.txt to the Dock", "dropping a document from the desktop did not add it")
    r.wait(r"desktop: /root/Desktop/notes\.txt settled into the Dock", "the document did not settle")
    r.away()
    names = r.names()
    if names[-3:] != ["projects", "notes.txt", "Bin"]:
        raise AssertionError(f"the document is not after the folder: {names}")
    d = r.dock()
    apps = names.index("projects")
    r.drag(grab("mines.app"), (d[apps - 1] + unit * 4 // 10, d[-1]), steps=12, hold=0.4)
    r.wait(r"desktop: added Mines to the Dock", "dropping an app from the desktop did not add it")
    r.wait(r"desktop: Mines settled into the Dock", "the app did not settle")
    r.away()
    names = r.names()
    if names.index("Mines") != apps:
        raise AssertionError(f"the app did not go at the end of the apps: {names}")
    r.notes.append("a folder, a document and an .app dragged from the desktop joined the Dock on the right sides of the divider")


def remove(r, pick):
    d = r.dock()
    names = r.names()
    at = names.index(pick)
    before = r.shots.take("dock-before-remove")
    since = len(r.g.out)
    r.drag((d[at], d[-1]), (d[at], d[-1] - 220), steps=8, hold=1.0, release=False)
    r.wait(r"desktop: Remove shown for the dragged Dock icon", "holding an icon off the Dock did not show Remove")
    hint = r.shots.take("dock-remove-hint")
    unit = d[1] - d[0]
    cy = d[-1] - 220 - unit // 2 - 16
    area = [lum(hint, x, y) for y in range(cy - 6, cy + 6, 2) for x in range(d[at] - 20, d[at] + 20, 2)]
    was = [lum(before, x, y) for y in range(cy - 6, cy + 6, 2) for x in range(d[at] - 20, d[at] + 20, 2)]
    if differ(area, was) < 6:
        raise AssertionError("the Remove label is not drawn above the dragged icon")
    r.g.send("mouse_button 0", 0.6)
    r.wait(rf"desktop: removed {pick} from the Dock", "releasing off the Dock did not remove the icon")
    m = r.wait(r"desktop: removal puff in (\d+) frames", "the removed icon did not vanish with a puff")
    if int(m.group(1)) < 3:
        raise AssertionError(f"the puff lasted {m.group(1)} frames")
    r.away()
    if pick in r.names():
        raise AssertionError(f"{pick} is still in the Dock: {r.names()}")
    r.notes.append(f"{pick} dragged off the Dock showed Remove and vanished in a {m.group(1)}-frame puff")
    d = r.dock()
    names = r.names()
    at = names.index("Terminal")
    since = len(r.g.out)
    r.drag((d[at], d[-1]), (d[at], d[-1] - 220), steps=8, hold=1.0)
    r.wait(r"desktop: Terminal is open, so it stays in the Dock", "a running app dragged off the Dock did not spring back")
    r.absent(r"desktop: Remove shown", since, "Remove was offered for a running app")
    r.wait(r"desktop: Terminal settled into the Dock", "the running app did not fly back")
    r.away()
    if r.names() != names:
        raise AssertionError("the Dock changed after dragging a running app off it")
    r.notes.append("Terminal, which is running, sprang back instead of being removed")


def restart(r):
    names = r.names()
    mark = len(r.g.out)
    r.g.serial(f"launchctl kill KILL {LABEL}\n")
    r.g.mark = mark
    r.wait(r"desktop: root is still logged in; restoring the desktop", "the window server did not come back logged in", 60)
    r.wait(r"desktop: dock has", "the restarted window server did not draw the Dock")
    r.g.pump(None, 2.0)
    r.g.send("mouse_move -3000 -3000", 0.3)
    r.g.pos = (0, 0)
    if r.names() != names:
        raise AssertionError(f"after the restart the Dock has {r.names()}, not {names}")
    r.notes.append("the Dock came back the same after the window server was killed")


def folder_blur(r):
    d = r.dock()
    r.click(d[1], d[-1])
    t = tiles(r)
    r.wait(r"desktop: Launchpad opened", "the Launchpad did not open")
    r.g.pump(None, 1.0)
    plain = r.shots.take("folder-plain")
    r.click(*t["Utilities"])
    r.wait(r"launchpad: opened folder Utilities", "clicking Utilities did not open it")
    m = r.wait(r"launchpad: folder panel at (-?\d+) (-?\d+) (\d+)x(\d+)", "the folder panel was not placed")
    px, py, pw, ph = (int(v) for v in m.groups())
    opened = r.wait(r"launchpad: folder opened in (\d+) frames, frame time median ([\d.]+) ms, worst ([\d.]+) ms, backdrop blurred in ([\d.]+) ms", "the folder did not animate open")
    if int(opened.group(1)) < 3:
        raise AssertionError(f"the folder opened in {opened.group(1)} frames")
    r.g.pump(None, 0.6)
    shot = r.shots.take("folder-open")
    skip = (px - 24, py - 24, px + pw + 24, py + ph + 24)
    area = (8, 40, WIDTH - 8, d[-1] - 60)
    l0, e0 = look(plain, area, skip)
    l1, e1 = look(shot, area, skip)
    inner = (px + 16, py + 16, px + pw - 16, py + ph - 16)
    _, ep = look(shot, inner)
    if l1 > l0 * 0.85:
        raise AssertionError(f"the backdrop behind the folder is not darker ({l0:.1f} before, {l1:.1f} with the folder)")
    if e1 > e0 * 0.2:
        raise AssertionError(f"the backdrop behind the folder is not blurred (sharp edges at {e0:.2f} % of points before, {e1:.2f} % with the folder)")
    if ep < max(e0, e1 * 10):
        raise AssertionError(f"the folder panel is not sharp against the backdrop (sharp edges at {ep:.2f} % in the panel, {e1:.2f} % behind)")
    r.notes.append(f"an open folder blurs and darkens the Launchpad (brightness {l0:.0f} to {l1:.0f}, sharp edges {e0:.2f} % to {e1:.2f} % of points; {ep:.1f} % in the panel)")
    r.g.send("sendkey esc", 0.8)
    closed = r.wait(r"launchpad: folder closed in (\d+) frames, frame time median ([\d.]+) ms, worst ([\d.]+) ms", "Esc did not animate the folder closed")
    r.g.pump(None, 0.5)
    r.click(*t["Utilities"])
    r.wait(r"launchpad: folder opened in", "Utilities did not open a second time")
    r.click(40, 60)
    r.wait(r"launchpad: folder closed in", "a click outside the panel did not close the folder")
    r.g.send("sendkey esc", 0.8)
    r.wait(r"desktop: Launchpad closed", "Esc did not close the Launchpad")
    return opened, closed


def read_settings(tmp, sd):
    part = os.path.join(tmp, "check.img")
    with open(sd, "rb") as f:
        f.seek(pt.START * 512)
        open(part, "wb").write(f.read(pt.SECTORS * 512))
    mnt = os.path.join(tmp, "mnt")
    os.makedirs(mnt, exist_ok=True)
    subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        return open(os.path.join(mnt, "bramble", "settings.txt")).read()
    finally:
        subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
        os.remove(part)


def gpu_checks(r):
    bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", r.g.out)
    if bad:
        raise AssertionError("the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace"))
    flicker = re.findall(rb"gpu: sim flicker[^\r\n]*", r.g.out)
    if flicker:
        raise AssertionError(f"{len(flicker)} reports of memory changing on screen; first: " + flicker[0].decode(errors="replace"))
    if b"composited by the display engine" in r.g.out:
        if b"gpu: sim check" not in r.g.out:
            raise AssertionError("the simulated display engine was never checked")
        r.g.serial("desktop stats\n")
        m = r.wait(r"display engine sim: (\d+) frames watched, \d+ with 4 or more planes, \d+ plane checks, (\d+) changes on screen", "desktop stats did not report the simulated display engine")
        if int(m.group(2)) != 0:
            raise AssertionError(f"{m.group(2)} changes on screen while the display engine showed them")
        return f"display engine (GPU=sim, checked against the CPU compositor, {m.group(1)} frames watched for flicker, none changed on screen)"
    return "CPU compositor"


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-dock-")
    began = time.time()
    try:
        sd = pt.card(tmp)
        g = pt.Guest(qemu, tmp, sd)
        r = Run(g, tmp)
        try:
            login(r)
            g.serial("mkdir -p /root/Desktop/projects; echo hi > /root/Desktop/notes.txt; cp /Applications/mines.app /root/Desktop/\n")
            desk_icons(r, ["projects", "notes.txt", "mines.app"])
            r.names()
            pick = add_from_launchpad(r)
            rearrange(r, pick)
            add_from_desktop(r)
            remove(r, pick)
            restart(r)
            opened, closed = folder_blur(r)
            costs = re.findall(rb"desktop: dock animation (\d+) frames, frame time median ([\d.]+) ms, worst ([\d.]+) ms", g.out)
            where = gpu_checks(r)
            names = r.names()
            g.pump(None, 2.5)
            g.serial("poweroff\n")
            g.expect("Shutting down", "poweroff did not start")
            g.pump(None, 1.0)
        finally:
            g.close()
        settings = read_settings(tmp, sd)
        items = re.search(r"dock items = ([^\n]*)", settings)
        if not items or items.group(1).split(",") != ["/root/Desktop/mines.app", "/root/Desktop/projects", "/root/Desktop/notes.txt"]:
            raise AssertionError("settings.txt on the card does not keep the Dock items:\n" + settings)
        keep = re.search(r"dock keep = ([^\n]*)", settings)
        if keep and pick in keep.group(1):
            raise AssertionError(f"{pick} is still kept in settings.txt:\n" + settings)
        r.notes.append("settings.txt on the card keeps the Dock items and order")
        g = pt.Guest(qemu, tmp, sd)
        r2 = Run(g, tmp)
        try:
            r2.wait(r"settings: loaded from the SD card", "the settings were not loaded at the second boot", 120)
            login(r2)
            r2.g.pump(None, 1.0)
            if r2.names() != names:
                raise AssertionError(f"after a reboot the Dock has {r2.names()}, not {names}")
            r.notes.append("after a reboot the Dock came back the same")
        finally:
            g.close()
        print("\nframe costs on " + where + ":")
        print(f"  folder open: {opened.group(1)} frames, median {opened.group(2)} ms, worst {opened.group(3)} ms; backdrop blurred once in {opened.group(4)} ms")
        print(f"  folder close: {closed.group(1)} frames, median {closed.group(2)} ms, worst {closed.group(3)} ms")
        for n, med, worst in costs:
            print(f"  dock animation: {n.decode()} frames, median {med.decode()} ms, worst {worst.decode()} ms")
        print(f"\nPASS ({where}, {time.time() - began:.0f} s): " + "; ".join(r.notes))
        return 0
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
