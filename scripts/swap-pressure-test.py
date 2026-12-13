#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import socket
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
WIDTH, HEIGHT = 1280, 720
SWAP = "384M"
SLOW = 20
NAMES = {" ": "spc", "\n": "ret", "$": "shift-4", "(": "shift-9", ")": "shift-0", "+": "shift-equal"}
PY = ('import array,sys,time;n=int(sys.argv[1])<<20;t=time.time();b=bytearray(n);v=memoryview(b).cast("Q");k=n>>12;'
      'v[::-512]=array.array("Q",range(k-1,-1,-1));ok=v[511::512].tolist()==list(range(k));'
      'm=dict(l.split(":")[:2] for l in open("/proc/meminfo"));u=(int(m["SwapTotal"].split()[0])-int(m["SwapFree"].split()[0]))>>10;'
      'print("py:",n>>20,"MiB","ok" if ok else "BAD",u,"MiB of swap in use",round(time.time()-t,1),"s");')
NODE = ('const f=(a,b)=>(a*31+b)|0,g=(n)=>{let s=0;for(let i=0;i<n;i++)s=f(s,i);return s},'
        'h=(n)=>{let a=new Float64Array(n);for(let i=0;i<n;i++)a[i]=Math.sqrt(i)*1.5;return a.reduce((x,y)=>x+y,0)};'
        'const want=[g(3e5),h(3e5)];let runs=0,bad=0;const check=()=>{runs++;if(g(3e5)!==want[0]||h(3e5)!==want[1])bad++};'
        'let text="";process.stdin.on("data",d=>{text+=d;check()});'
        'process.stdin.on("end",()=>{check();process.stdout.write(text);'
        'console.log(bad||!text.includes("all ok")?"BAD node: "+bad+" wrong results":"node: JIT code gave the same results "+runs+" times under pressure")})')


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ct = load("cardpkgtest", "cardpkg-test.py")
fail = ct.fail


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    return int(m[1]), int(m[2]), data[m.end():]


class Desk:
    def __init__(self, g, sock_path, tmp):
        self.g, self.tmp, self.n = g, tmp, 0
        self.mon = None
        for _ in range(100):
            try:
                self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.mon.connect(sock_path)
                break
            except OSError:
                time.sleep(0.1)
        self.worst = 0.0
        self.probes = []
        self.pos = (0, 0)

    def send(self, line, wait=0.05):
        self.mon.sendall(line.encode() + b"\n")
        self.g.pump(None, wait)

    def type(self, text):
        for k in keys(text):
            self.send(f"sendkey {k}")

    def go(self, x, y):
        self.send(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", 0.3)
        self.pos = (x, y)

    def click(self, x, y):
        self.go(x, y)
        self.send("mouse_button 1", 0.12)
        self.send("mouse_button 0", 0.3)

    def last(self, pattern):
        found = re.findall(pattern.encode(), self.g.out)
        if not found:
            fail(f"no {pattern!r} in the log")
        return found[-1].decode()

    def shot(self, name):
        path = os.path.join(self.tmp, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
        self.send(f"screendump {path}", 0.3)
        for _ in range(100):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            self.g.pump(None, 0.1)
        w, h, body = pixels(path)
        if (w, h) != (WIDTH, HEIGHT):
            fail(f"the screen is {w}x{h}")
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        return body

    def login(self):
        if not self.g.pump("desktop: ", 300):
            fail("the desktop did not start")
        self.g.pump(None, 2)
        self.type("root\n")
        if not self.g.pump("desktop: root logged in", 90):
            fail("could not log in at the desktop")
        if not self.g.pump("terminal: tab 1 opened", 90):
            fail("no Terminal window after logging in at the desktop")
        self.g.pump(None, 3)
        self.send("mouse_move -3000 -3000", 0.3)
        self.pos = (0, 0)
        self.probe("before")
        self.launchpad("before")

    def changed(self, before, word, why):
        changed, until = 0, time.time() + 60
        while changed < 3 and time.time() < until:
            self.g.pump(None, 1)
            after = self.shot(f"probe-{self.n}-after")
            changed = sum(1 for i in range(0, len(after), 3 * 97) if after[i:i + 3] != before[i:i + 3])
        if changed < 3:
            fail(f"the screen did not change within 60 s after {word} ({why})")
        return changed

    def note(self, what, why, took, changed):
        self.worst = max(self.worst, took)
        self.probes.append((f"{what} {why}", took, changed))

    def launchpad(self, why):
        self.n += 1
        x, y = self.last(r"desktop: Terminal opened window \d+ at (\d+ \d+)").split()
        names = self.last(r"desktop: dock has ([^\r\n]*)").split("|")
        dock = [int(v) for v in self.last(r"desktop: dock at ([\d ]+)").split()]
        before = self.shot(f"probe-{self.n}-before")
        start = len(self.g.out)
        t = time.time()
        self.click(dock[names.index("Launchpad")], dock[-1])
        if not self.g.pump("desktop: Launchpad opened", 240, start):
            fail(f"the Launchpad did not open ({why}) within 240 s")
        opened = time.time() - t
        changed = self.changed(before, "the Launchpad opened", why)
        took = time.time() - t
        self.note("Launchpad", why, took, changed)
        print(f"\n== desktop probe {self.n} ({why}): the Launchpad opened {opened:.1f} s after the click and the screen showed it at {took:.1f} s ({changed} samples changed)")
        start = len(self.g.out)
        self.send("sendkey esc", 0.3)
        if not self.g.pump("desktop: Launchpad closed", 240, start):
            fail(f"Esc did not close the Launchpad ({why}) within 240 s")
        self.click(int(x) + 200, int(y) + 200)
        self.go(WIDTH // 2, HEIGHT // 3)
        self.g.pump(None, 1)

    def probe(self, why):
        self.n += 1
        word = f"alive{1000 + self.n}"
        before = self.shot(f"probe-{self.n}-before")
        start = len(self.g.out)
        t = time.time()
        self.type(f"echo alive$((1000+{self.n}))\n")
        if not self.g.pump(word, 240, start):
            fail(f"the Terminal did not print {word} ({why}) within 240 s")
        printed = time.time() - t
        changed = self.changed(before, f"the Terminal printed {word}", why)
        took = time.time() - t
        self.note("Terminal", why, took, changed)
        print(f"\n== desktop probe {self.n} ({why}): the Terminal printed {word} {printed:.1f} s after the keys were sent and the screen showed it at {took:.1f} s ({changed} samples changed)")


def start(g, command):
    mark = len(g.out)
    g.write(command + "; echo cardpkg-st-$?\r")
    return mark


def finish(g, mark, seconds, desk=None, every=0):
    end = time.time() + seconds
    probe_at = time.time() + every
    while time.time() < end:
        m = re.search(rb"cardpkg-st-(\d+)\r?\n", g.out[mark:])
        if m:
            g.pump(ct.PROMPT, 10, mark + m.end())
            text = g.out[mark:mark + m.start()].decode(errors="replace")
            return int(m[1]), text.split("cardpkg-st-$?", 1)[-1]
        if b"PANIC" in g.out[mark:]:
            fail("the kernel panicked")
        if desk and every and time.time() >= probe_at:
            (desk.probe if desk.n % 2 else desk.launchpad)("during pressure")
            probe_at = time.time() + every
        g.pump(None, 0.3)
    fail(f"no result after {seconds} s")


def run(g, command, seconds, want=(), status=0, desk=None, every=0):
    t = time.time()
    code, text = finish(g, start(g, command), seconds, desk, every)
    took = time.time() - t
    missing = [w for w in want if w not in text]
    if (status is not None and code != status) or missing or "BAD" in text:
        fail(f"{command}: status {code}, missing {missing}")
    print(f"\n== {command[:60]}: status {code} in {took:.0f} s")
    return text, took


def login(g):
    if not g.pump("bramble login: ", 1800):
        fail("the kernel did not reach the login prompt")
    if b"PANIC" in g.out:
        fail("the kernel panicked while starting")
    g.pump(None, 1)
    g.write("root\r")
    if not g.pump("Password: ", 30):
        fail("no password prompt")
    g.write("root\r")
    if not g.pump(ct.PROMPT, 60):
        fail("root could not log in")


def swap_used(g):
    m = re.search(r"Swap:\s+(\d+)\s+(\d+)\s+(\d+)", g.sh("free -m", ["Swap:"]))
    return int(m[1]), int(m[2])


def main():
    cpio, config, packages = sys.argv[1:4]
    qemu = sys.argv[4:]
    tmp = tempfile.mkdtemp(prefix="bramble-swappress-")
    card = os.path.join(tmp, "card.img")
    sock_path = os.path.join(tmp, "monitor")
    ct.pt.make_card(card, [("bramble-firmware.cpio", cpio), ("config.txt", config), ("bramble-packages.cpio", packages)])
    g = ct.Guest(qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"], card)
    results = []
    try:
        desk = Desk(g, sock_path, tmp)
        login(g)
        g.sh(f"swapctl default {SWAP}", ["from the next start"])
        g.sh("swapon -a", seconds=900)
        g.sh("swapon -s", ["swapfile"])
        g.sh("python3 -c 'print(6 * 7)'", ["42"], seconds=600)
        total, used = re.search(r"Mem:\s+(\d+)\s+(\d+)", g.sh("free -m", ["Mem:"])).groups()
        total, used = int(total), int(used)
        swap_total, _ = swap_used(g)
        ram = total - used
        big = total + swap_total // 6
        print(f"\n== {total} MiB of RAM, {ram} MiB free, {swap_total} MiB of swap; each program touches {big} MiB")
        if swap_total < 256:
            fail(f"the swap file is only {swap_total} MiB")
        desk.login()

        text, took = run(g, f"swappress touch {big}", 1500, ["all ok"], desk=desk, every=60)
        peak = int(re.search(r"(\d+) MiB of swap in use at the peak", text)[1])
        if peak < 32:
            fail(f"swappress touched {big} MiB but only {peak} MiB went to swap")
        after = swap_used(g)[1]
        results.append(f"C program: {big} MiB touched and read back, {peak} MiB of swap at the peak, {after} MiB after it ended, {took:.0f} s")
        if after > peak // 2:
            fail(f"{after} MiB of swap was still in use after the C program ended")

        text, took = run(g, f"python3 -c '{PY}' {big}", 1500, ["py:", "MiB ok"], desk=desk, every=90)
        py_swap = int(re.search(r"ok (\d+) MiB of swap in use", text)[1])
        if py_swap < 32:
            fail(f"python3 touched {big} MiB but only {py_swap} MiB was in swap")
        results.append(f"python3: {big} MiB touched and read back, {py_swap} MiB of swap in use at the end, {took:.0f} s")

        half = big // 2 + 32
        two = PY + 'r=sys.stdin.read();sys.stdout.write(r);sys.exit(0 if ok and "all ok" in r else 1)'
        text, took = run(g, f"swappress touch {half} | python3 -c '{two}' {half}", 1800, ["all ok", "MiB ok"])
        results.append(f"C program and python3 at once: {half} MiB each, {took:.0f} s")

        fork = ram * 3 // 5
        text, took = run(g, f"swappress fork {fork}", 1500, ["fork: all ok"])
        results.append(f"fork: {fork} MiB parent, copy-on-write pages checked after swap-in, {took:.0f} s")

        text, took = run(g, f"swappress jit 4 {big - 64}", 1500, ["jit: all ok"])
        results.append(f"JIT (memfd RW/RX and mprotect): 3 rounds under {big - 64} MiB of pressure, {took:.0f} s")

        if os.environ.get("SWAP_PRESSURE_NODE", "1") != "0":
            text, took = run(g, f"swappress touch {big - 96} | node -e '{NODE}'", 1800, ["node: JIT code gave the same results", "all ok"])
            results.append(f"node: JIT code checked while {big - 96} MiB was touched, {took:.0f} s")

        hog = total + swap_total + 512
        text, took = run(g, f"swappress hog {hog}", 1500, ["out of memory"], status=None)
        if "BAD hog" in text or "hog: touching" not in text:
            fail("the hog was not stopped")
        seen = [int(v) for v in re.findall(r"MiB touched, (\d+) MiB of swap in use", text)]
        if not seen or max(seen) < swap_total * 3 // 4:
            fail(f"the hog was killed before swap filled (swap in use {max(seen or [0])} of {swap_total} MiB)")
        results.append(f"swap full: the hog was killed with {max(seen)} of {swap_total} MiB of swap in use, {took:.0f} s")
        after = swap_used(g)[1]
        if after > swap_total // 4:
            fail(f"{after} MiB of swap stayed in use after the hog was killed")
        run(g, "swappress touch 64", 300, ["all ok"])
        desk.probe("after the out-of-memory kill")
        g.off()
    finally:
        g.close()
    print("\n==== swap pressure ====")
    for r in results:
        print("  " + r)
    for why, took, changed in desk.probes:
        print(f"  desktop {why}: answered in {took:.1f} s")
    if desk.worst > SLOW:
        print(f"\nFAIL: the desktop took {desk.worst:.0f} s to answer while memory was under pressure")
        return 1
    print("\nPASS: programs bigger than RAM run with swap, copy-on-write and JIT pages come back intact, the desktop answers, and running out of swap kills cleanly")
    return 0


if __name__ == "__main__":
    sys.exit(main())
