#!/usr/bin/env python3
import http.server
import importlib.util
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


bt = load("browsertest", "browser-test.py")
pkgapp = bt.pkgapp
pkgapp.TIMEOUT = 3600

SEQUENCE = ["text", "layout", "js", "scroll", "done"]
LIMITS = {"window": 45.0, "scroll_median": 60, "calls_per_frame": 1200, "wasted_per_frame": 300}

REPORT = """
function nav() {
    var t = performance.timing, s = t.navigationStart;
    return "&response=" + (t.responseEnd - s) + "&dom=" + (t.domContentLoadedEventEnd - s) + "&load=" + (t.loadEventEnd - s);
}
function send(page, extra, then) {
    var img = new Image();
    var go = function () { if (then) then(); };
    img.onload = go;
    img.onerror = go;
    img.src = "/beacon?page=" + page + "&run=" + RUN + "&now=" + Math.round(performance.now()) + nav() + extra;
}
function next() {
    var seq = SEQ.split(","), at = seq.indexOf(PAGE);
    if (at >= 0 && at + 1 < seq.length) location.href = "/" + seq[at + 1] + ".html?run=" + RUN + "&seq=" + SEQ;
}
function painted(f) {
    requestAnimationFrame(function () { requestAnimationFrame(function () { f(Math.round(performance.now())); }); });
}
var Q = new URLSearchParams(location.search);
var RUN = Q.get("run") || "run", SEQ = Q.get("seq") || "%s";
""" % ",".join(SEQUENCE)

HEAD = """<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>{title}</title>
<style>{style}</style></head>
<body>{body}
<script>{report}
var PAGE = "{page}";
{script}
</script>
</body></html>
"""

WORDS = ("browser window kernel core thread frame paint layout script memory page system call buffer copy surface pixel "
         "raspberry board display engine shared queue socket message event timer clock futex scroll text style grid "
         "flex image font glyph shadow border colour gradient render compose present swap wayland bridge server").split()


def words(rng, n):
    return " ".join(rng.choice(WORDS) for _ in range(n))


def text_page():
    rng = random.Random(7)
    parts = ["<article style='max-width:46em;margin:24px auto;padding:0 16px'>", "<h1>A long article for timing text layout</h1>"]
    for i in range(140):
        if i % 12 == 0:
            parts.append(f"<h2>Section {i // 12 + 1}: {words(rng, 4)}</h2>")
        if i % 17 == 5:
            parts.append("<ul>" + "".join(f"<li>{words(rng, 9)}</li>" for _ in range(5)) + "</ul>")
        s = words(rng, 90).capitalize()
        s = s.replace(" frame ", " <b>frame</b> ").replace(" kernel ", " <i>kernel</i> ").replace(" pixel ", " <a href='#'>pixel</a> ")
        parts.append(f"<p>{s}.</p>")
    parts.append("</article>")
    style = "body{margin:0;font-family:serif;font-size:17px;line-height:1.5;color:#222;background:#fdfdf8} h1,h2{font-family:sans-serif} b{color:#a33}"
    script = "window.addEventListener('load', function () { painted(function (p) { send(PAGE, '&paint=' + p + '&chars=' + document.body.textContent.length, next); }); });"
    return HEAD.format(title="Text", style=style, body="\n".join(parts), report=REPORT, page="text", script=script)


def layout_page():
    rng = random.Random(11)
    cards = []
    for i in range(360):
        hue = (i * 37) % 360
        cards.append(
            f"<div class='card'><div class='top'><span class='dot' style='background:hsl({hue},60%,50%)'></span><h3>Card {i}</h3><span class='tag'>{rng.choice(WORDS)}</span></div>"
            f"<p>{words(rng, 18)}</p><div class='bar'><div style='width:{rng.randint(10, 100)}%'></div></div></div>"
        )
    style = (
        "body{margin:0;font-family:sans-serif;background:#eef1f5;color:#223} header{position:sticky;top:0;background:#264653;color:#fff;padding:12px 20px;z-index:2}"
        " .grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(190px,1fr));gap:14px;padding:16px}"
        " .card{background:linear-gradient(180deg,#fff,#f4f6fa);border:1px solid #d6dbe3;border-radius:10px;padding:10px;box-shadow:0 2px 6px rgba(0,0,0,.15)}"
        " .top{display:flex;align-items:center;gap:8px} .top h3{flex:1;margin:0;font-size:15px} .dot{width:14px;height:14px;border-radius:50%}"
        " .tag{font-size:11px;padding:2px 6px;border-radius:8px;background:#e9c46a} .card p{font-size:13px;line-height:1.35}"
        " .bar{height:6px;border-radius:3px;background:#dde} .bar div{height:6px;border-radius:3px;background:#2a9d8f} .narrow .grid{width:70%}"
    )
    body = "<header>Layout timing: grid, flex, gradients, rounded corners and shadows</header><div class='grid' id='g'>" + "".join(cards) + "</div>"
    script = """window.addEventListener('load', function () {
    painted(function (p) {
        var t0 = performance.now();
        for (var i = 0; i < 6; i++) { document.body.classList.toggle('narrow'); document.body.offsetHeight; }
        var relayout = Math.round((performance.now() - t0) / 6);
        painted(function (q) { send(PAGE, '&paint=' + p + '&relayout=' + relayout + '&repaint=' + (q - p) + '&cards=' + document.querySelectorAll('.card').length, next); });
    });
});"""
    return HEAD.format(title="Layout", style=style, body=body, report=REPORT, page="layout", script=script)


def js_page():
    style = "body{font-family:sans-serif;margin:24px} #out{font-size:20px}"
    body = "<h1>JavaScript timing</h1><p id='out'>running</p>"
    script = """var N = parseInt(Q.get("n") || "1", 10);
function sieve(n) { var a = new Uint8Array(n + 1), c = 0; for (var i = 2; i <= n; i++) { if (!a[i]) { c++; for (var j = i * 2; j <= n; j += i) a[j] = 1; } } return c; }
function objects(n) { var a = []; for (var i = 0; i < n; i++) a.push({ id: i, name: "item" + (i * 7919 % n), v: (i * 31) % 1000 }); a.sort(function (x, y) { return x.v - y.v || (x.name < y.name ? -1 : 1); }); var s = 0; for (var k = 0; k < a.length; k++) s += a[k].id * (k & 7); return s; }
function strings(n) { var parts = []; for (var i = 0; i < n; i++) parts.push("row " + i + " value " + (i * i % 997)); var joined = parts.join("\\n"); var back = joined.split("\\n").length; var o = JSON.parse(JSON.stringify(parts.map(function (p, i) { return { p: p, i: i }; }))); return back + o.length; }
function regex(n) { var re = /([a-z]+)(\\d+)@([a-z]+)\\.com/, hits = 0; for (var i = 0; i < n; i++) { if (re.test("user" + i + " mail" + i + "@host" + (i % 10 ? "" : "x") + ".com")) hits++; } return hits; }
function dom(n) { var f = document.createDocumentFragment(); for (var i = 0; i < n; i++) { var d = document.createElement("div"); d.textContent = "node " + i; d.className = "n" + (i % 5); f.appendChild(d); } var box = document.createElement("div"); box.appendChild(f); document.body.appendChild(box); var h = box.offsetHeight; document.body.removeChild(box); return h; }
function time(f, arg) { var t = performance.now(); var r = f(arg); return [Math.round(performance.now() - t), r]; }
window.addEventListener('load', function () {
    painted(function (p) {
        var r = { sieve: time(sieve, 120000 * N), objects: time(objects, 20000 * N), strings: time(strings, 8000 * N), regex: time(regex, 8000 * N), dom: time(dom, 1500 * N) };
        var total = 0, q = "";
        for (var k in r) { total += r[k][0]; q += "&" + k + "=" + r[k][0]; }
        document.getElementById("out").textContent = "total " + total + " ms" + q;
        send(PAGE, '&paint=' + p + '&total=' + total + q + '&check=' + r.sieve[1], next);
    });
});"""
    return HEAD.format(title="JS", style=style, body=body, report=REPORT, page="js", script=script)


def scroll_page():
    rng = random.Random(5)
    parts = []
    for i in range(90):
        parts.append(f"<div class='row'><div class='pic' style='background:hsl({i * 23 % 360},55%,60%)'></div><p>{words(rng, 40)}</p></div>")
    style = "body{margin:0;font-family:sans-serif;font-size:15px;background:#fff} .row{display:flex;gap:12px;padding:10px 18px;border-bottom:1px solid #eee} .pic{width:64px;height:64px;border-radius:8px;flex:none} p{margin:0}"
    script = """window.addEventListener('load', function () {
    painted(function (p) {
        var frames = parseInt(Q.get("frames") || "90", 10), stamps = [], step = 24;
        function tick(t) {
            stamps.push(t);
            if (stamps.length > frames) {
                var d = [];
                for (var i = 1; i < stamps.length; i++) d.push(stamps[i] - stamps[i - 1]);
                d.sort(function (a, b) { return a - b; });
                var span = stamps[stamps.length - 1] - stamps[0];
                send(PAGE, '&paint=' + p + '&frames=' + d.length + '&median=' + Math.round(d[d.length >> 1]) + '&p95=' + Math.round(d[Math.floor(d.length * 0.95)]) + '&worst=' + Math.round(d[d.length - 1]) + '&span=' + Math.round(span) + '&y=' + Math.round(window.scrollY), next);
                return;
            }
            window.scrollBy(0, step);
            requestAnimationFrame(tick);
        }
        requestAnimationFrame(tick);
    });
});"""
    return HEAD.format(title="Scroll", style=style, body="".join(parts), report=REPORT, page="scroll", script=script)


def start_page():
    script = "window.addEventListener('load', function () { painted(function (p) { send(PAGE, '&paint=' + p, next); }); });"
    return HEAD.format(title="Start", style="body{font-family:sans-serif;margin:40px;background:#fff}", body="<h1>Browser speed</h1><p>Starting.</p>", report=REPORT.replace('SEQ = Q.get("seq") || "', 'SEQ = Q.get("seq") || "start,'), page="start", script=script)


def done_page():
    script = "window.addEventListener('load', function () { painted(function (p) { send(PAGE, '&paint=' + p, null); }); });"
    return HEAD.format(title="Done", style="body{font-family:sans-serif;margin:40px}", body="<h1>Done</h1>", report=REPORT, page="done", script=script)


PAGES = {"start": start_page, "text": text_page, "layout": layout_page, "js": js_page, "scroll": scroll_page, "done": done_page}


def write_pages(root):
    os.makedirs(root, exist_ok=True)
    for name, make in PAGES.items():
        with open(os.path.join(root, name + ".html"), "w") as f:
            f.write(make())


SPEED_KEYS = ("calls", "core0_us", "slices", "wait_us", "lag_us")


def parse_speed(lines):
    out = {"threads": {}, "calls": {}}
    for line in lines:
        f = line.split()
        if not f:
            continue
        if f[0] == "seconds" and len(f) >= 2:
            out["seconds"] = int(f[1])
        elif f[0] == "calls" and len(f) >= 4:
            out["calls_total"], out["core0_us"] = int(f[1]), int(f[3])
        elif f[0] == "slices" and len(f) >= 6:
            out["slices"], out["wait_us"], out["lag_us"] = int(f[1]), int(f[3]), int(f[5])
        elif f[0] == "wait_hist":
            out["wait_hist"] = [int(x) for x in f[2::2]]
        elif f[0] == "lag_hist":
            out["lag_hist"] = [int(x) for x in f[2::2]]
        elif f[0] == "cores":
            out["cores"] = {int(k): int(v) for k, v in (x.split(":") for x in f[1:] if ":" in x)}
            if "idle0_ms" in f:
                out["idle0_ms"] = int(f[f.index("idle0_ms") + 1])
        elif f[0] == "presents" and len(f) >= 8:
            out["presents"], out["present_bytes"], out["swaps"], out["swap_pixels"] = int(f[1]), int(f[3]), int(f[5]), int(f[7])
        elif f[0] == "file_pages" and len(f) >= 4:
            out["file_pages"], out["file_us"] = int(f[1]), int(f[3])
        elif f[0] == "events" and len(f) >= 8:
            out["events"], out["keyed"], out["net"], out["notify"] = int(f[1]), int(f[3]), int(f[5]), int(f[7])
        elif f[0] == "call" and len(f) == 4:
            out["calls"][int(f[1])] = (int(f[2]), int(f[3]))
        elif f[0] == "thread" and len(f) >= 5:
            kv = dict(zip(f[5::2], (int(x) for x in f[6::2])))
            kv.update(tgid=int(f[2]), layer=f[3], name=f[4])
            out["threads"][int(f[1])] = kv
    return out


def diff_speed(a, b):
    d = {k: b.get(k, 0) - a.get(k, 0) for k in ("calls_total", "core0_us", "slices", "wait_us", "lag_us", "presents", "present_bytes", "swaps", "swap_pixels", "idle0_ms", "events", "keyed", "net", "notify", "file_pages", "file_us")}
    d["cores"] = {c: b.get("cores", {}).get(c, 0) - a.get("cores", {}).get(c, 0) for c in b.get("cores", {})}
    d["wait_hist"] = [y - x for x, y in zip(a.get("wait_hist", [0] * 5), b.get("wait_hist", [0] * 5))]
    d["calls"] = {}
    for nr, (n, us) in b["calls"].items():
        n0, us0 = a["calls"].get(nr, (0, 0))
        if n - n0 > 0:
            d["calls"][nr] = (n - n0, us - us0)
    d["threads"] = {}
    for tid, t in b["threads"].items():
        t0 = a["threads"].get(tid, {})
        dt = {k: v - t0.get(k, 0) for k, v in t.items() if isinstance(v, int) and k != "tgid"}
        dt.update(tgid=t["tgid"], layer=t["layer"], name=t["name"])
        if dt.get("calls", 0) or dt.get("away_us", 0) or dt.get("local_us", 0):
            d["threads"][tid] = dt
    return d


SYSCALLS = {17: "getcwd", 19: "eventfd2", 20: "epoll_create1", 21: "epoll_ctl", 22: "epoll_pwait", 23: "dup", 24: "dup3", 25: "fcntl", 29: "ioctl", 35: "unlinkat", 46: "ftruncate", 48: "faccessat", 56: "openat", 57: "close", 59: "pipe2", 61: "getdents64", 62: "lseek", 63: "read", 64: "write", 65: "readv", 66: "writev", 67: "pread64", 72: "pselect6", 73: "ppoll", 78: "readlinkat", 79: "newfstatat", 80: "fstat", 85: "timerfd_create", 86: "timerfd_settime", 93: "exit", 94: "exit_group", 96: "set_tid_address", 98: "futex", 99: "set_robust_list", 101: "nanosleep", 113: "clock_gettime", 115: "clock_nanosleep", 117: "ptrace", 122: "sched_setaffinity", 123: "sched_getaffinity", 124: "sched_yield", 129: "kill", 131: "tgkill", 134: "rt_sigaction", 135: "rt_sigprocmask", 139: "rt_sigreturn", 140: "setpriority", 141: "getpriority", 160: "uname", 167: "prctl", 172: "getpid", 173: "getppid", 174: "getuid", 175: "geteuid", 176: "getgid", 177: "getegid", 178: "gettid", 179: "sysinfo", 198: "socket", 199: "socketpair", 200: "bind", 201: "listen", 203: "connect", 206: "sendto", 207: "recvfrom", 208: "setsockopt", 209: "getsockopt", 211: "sendmsg", 212: "recvmsg", 214: "brk", 215: "munmap", 216: "mremap", 220: "clone", 221: "execve", 222: "mmap", 226: "mprotect", 227: "msync", 233: "madvise", 242: "accept4", 260: "wait4", 261: "prlimit64", 274: "sched_setattr", 278: "getrandom", 279: "memfd_create", 281: "execveat", 283: "membarrier", 1025: "win_open", 1026: "win_present", 1027: "win_event", 1047: "win_surface", 1048: "win_swap", 1050: "ws_hello", 1051: "ws_display", 1055: "ws_relay"}


class Speed:
    def __init__(self, g):
        self.g = g

    def snapshot(self):
        rows = bt.answer(self.g, "cat /proc/bramble/speed")
        return parse_speed(rows)


def summary(name, d, seconds):
    lines = [f"-- {name}: {seconds:.1f} s on the host"]
    lines.append(f"   system calls {d['calls_total']} ({d['calls_total'] / max(seconds, 0.001):.0f}/s), core 0 handling them {d['core0_us'] / 1000:.0f} ms; slices {d['slices']}, waiting for core 0 {d['wait_us'] / 1000:.0f} ms, waiting to start on a core {d['lag_us'] / 1000:.0f} ms")
    lines.append(f"   wait for core 0 per slice: <10us {d['wait_hist'][0]}, <100us {d['wait_hist'][1]}, <1ms {d['wait_hist'][2]}, <10ms {d['wait_hist'][3]}, >=10ms {d['wait_hist'][4]}")
    lines.append(f"   busy ms per core: {d['cores']}, core 0 idle {d['idle0_ms']} ms; presents {d['presents']} ({d['present_bytes'] >> 10} KiB copied), swaps {d['swaps']} ({d['swap_pixels'] * 4 >> 10} KiB)")
    lines.append(f"   wake events {d['events']} ({d['keyed']} for one file), network {d['net']}, notify {d['notify']}; file pages read {d['file_pages']} ({d['file_us'] // 1000} ms)")
    top = sorted(d["calls"].items(), key=lambda kv: -kv[1][0])[:12]
    lines.append("   calls: " + ", ".join(f"{SYSCALLS.get(nr, nr)} {n} ({us // 1000} ms)" for nr, (n, us) in top))
    slow = sorted(d["calls"].items(), key=lambda kv: -kv[1][1])[:6]
    lines.append("   slowest calls in all: " + ", ".join(f"{SYSCALLS.get(nr, nr)} {us // 1000} ms ({n})" for nr, (n, us) in slow))
    procs = {}
    for tid, t in d["threads"].items():
        key = (t["tgid"], t["layer"])
        p = procs.setdefault(key, {"name": None, "away_us": 0, "local_us": 0, "call_us": 0, "calls": 0, "wait_us": 0, "blocked": 0, "retried": 0, "wasted": 0, "faults": 0, "fault_us": 0, "threads": 0})
        if tid == t["tgid"]:
            p["name"] = t["name"]
        p["threads"] += 1
        for k in ("away_us", "local_us", "call_us", "calls", "wait_us", "blocked", "retried", "wasted", "faults", "fault_us"):
            p[k] += t.get(k, 0)
    for (tgid, layer), p in sorted(procs.items(), key=lambda kv: -(kv[1]["away_us"] + kv[1]["local_us"] + kv[1]["call_us"])):
        lines.append(f"   {p['name'] or '?'}[{tgid}{'w' if layer == 'w' else ''}] threads {p['threads']}: user {p['away_us'] // 1000} ms on cores 1-3 + {p['local_us'] // 1000} ms on core 0, calls {p['calls']} ({p['call_us'] // 1000} ms on core 0), wait {p['wait_us'] // 1000} ms, blocked {p['blocked']}, retried {p['retried']} ({p['wasted']} blocked again), faults {p['faults']} ({p['fault_us'] // 1000} ms)")
    busiest = sorted(d["threads"].items(), key=lambda kv: -(kv[1].get("away_us", 0) + kv[1].get("local_us", 0)))[:10]
    lines.append("   busiest threads: " + ", ".join(f"{t['name']}[{tid}] {(t.get('away_us', 0) + t.get('local_us', 0)) // 1000} ms" for tid, t in busiest))
    return "\n".join(lines)


def check(label, opened, pages, phases):
    scroll, d = pages["scroll"], phases["scroll"]
    frames = int(scroll["frames"])
    wasted = sum(t.get("wasted", 0) for t in d["threads"].values())
    found = {"window": opened, "scroll_median": int(scroll["median"]), "calls_per_frame": d["calls_total"] / frames, "wasted_per_frame": wasted / frames}
    print(f"== {label}: limits " + ", ".join(f"{k} {v:.1f} (at most {LIMITS[k]})" for k, v in found.items()), flush=True)
    assert pages["js"]["check"] == "11301", f"{label}: the JavaScript page computed {pages['js']['check']}, not 11301"
    assert frames == 90, f"{label}: the scroll page drew {frames} frames, not 90"
    assert d["presents"] == 0, f"{label}: the bridge copied {d['presents']} frames with the present call while scrolling"
    for k, v in found.items():
        assert v <= LIMITS[k], f"{label}: {k} is {v:.1f}, more than {LIMITS[k]}"


def run_once(g, server, term, label, env, results, sp):
    with server.lock:
        server.beacons.clear()
    url = f"{server.base}start.html?run={label}"
    command = (f"env {env} cog {url}" if env else f"cog {url}")
    g.click(term[0] + term[2] // 2, term[1] + term[3] // 2, 1.0)
    bt.type_text(g, command)
    before = sp.snapshot()
    began = time.time()
    start = len(g.out)
    bt.type_text(g, "\n")
    win = g.expect_re(r"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", f"{label}: Cog did not open a window", 900)
    opened = time.time() - began
    bt.evidence(f"{label}: window {win[3]}x{win[4]} opened {opened:.1f} s after the command")
    marks = {"window": opened}
    phases = []
    last = sp.snapshot()
    last_t = time.time()
    phases.append(("launch to window", diff_speed(before, last), last_t - began))
    for page in ["start"] + SEQUENCE:
        v = server.wait(page, g, 900)
        t = time.time()
        marks[page] = t - began
        snap = sp.snapshot()
        phases.append((page, diff_speed(last, snap), t - last_t))
        last, last_t = snap, time.time()
        results.setdefault(label, {})[page] = dict(v, host=round(t - began, 1))
        bt.evidence(f"{label}: {page} reported {round(t - began, 1)} s after launch: {v}")
        server.release()
    pools = sorted({int(p, 16) for p in re.findall(rb"executable pool reservation at (0x[0-9a-fA-F]+)", g.out[start:])})
    results[label]["pools"] = [hex(p) for p in pools]
    bt.evidence(f"{label}: executable pools " + (", ".join(hex(p) for p in pools) or "not reported"))
    procs = bt.named(bt.processes(g), "COMMAND", "cog", "WPEWebProcess", "WPENetworkProcess", "wayland.app", "windowserver.app")
    mem = bt.answer(g, "free -m")
    results[label]["memory"] = procs + mem
    whole = diff_speed(before, last)
    results[label]["whole"] = {k: v for k, v in whole.items() if k != "threads"}
    bt.evidence(f"{label}: memory\n" + "\n".join(procs + mem))
    for name, d, secs in phases:
        print(summary(f"{label}: {name}", d, secs))
    print(summary(f"{label}: whole run", whole, last_t - began))
    check(label, opened, results[label], {name: d for name, d, _ in phases})
    assert any(pools) == ("useJIT=false" not in env), f"{label}: executable pools {results[label]['pools'] or 'not reported'} do not match {env}"
    g.key("meta_l-w", 3.0)
    end = time.time() + 120
    while bt.named(bt.processes(g), "cog", "WPEWebProcess", "WPENetworkProcess"):
        assert time.time() < end, f"{label}: the Browser did not end after Cmd+W"
        g.pump(None, 3)


class Server(bt.Server):
    def __init__(self, root):
        super().__init__(root)
        self.go = threading.Event()
        outer = self
        base = self.httpd.RequestHandlerClass

        class Handler(base):
            def do_GET(self):
                url = urllib.parse.urlsplit(self.path)
                if url.path != "/beacon":
                    return super().do_GET()
                outer.go.clear()
                with outer.lock:
                    outer.beacons.append(dict(urllib.parse.parse_qsl(url.query), at=time.time()))
                outer.go.wait(600)
                body = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"
                self.send_response(200)
                self.send_header("Content-Type", "image/gif")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.httpd.RequestHandlerClass = Handler

    def wait(self, page, g, seconds):
        return self.beacon(page, g, seconds)

    def release(self):
        self.go.set()


def serve(port):
    www = os.path.join(tempfile.mkdtemp(prefix="bramble-speed-"), "www")
    write_pages(www)
    pages = bt.Server(www)
    pages.httpd.shutdown()
    pages.httpd.server_close()
    httpd = http.server.ThreadingHTTPServer(("0.0.0.0", port), pages.httpd.RequestHandlerClass)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    print(f"serving the speed pages on port {port}: on Bramble run cog http://THIS-MAC:{port}/start.html?run=pi", flush=True)
    shown = 0
    try:
        while True:
            time.sleep(0.5)
            with pages.lock:
                new, shown = pages.beacons[shown:], len(pages.beacons)
            for b in new:
                print(json.dumps(b), flush=True)
    except KeyboardInterrupt:
        httpd.shutdown()


def diff_files(a, b):
    sa, sb = (parse_speed(open(x).read().splitlines()) for x in (a, b))
    print(summary(f"{a} to {b}", diff_speed(sa, sb), sb.get("seconds", 0) - sa.get("seconds", 0)))


def main():
    if sys.argv[1] == "--serve":
        return serve(int(sys.argv[2]))
    if sys.argv[1] == "--diff":
        return diff_files(sys.argv[2], sys.argv[3])
    pkgs, cpio = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    rest = sys.argv[3:]
    split = rest.index("--")
    parts, qemu = rest[:split], rest[split + 1:]
    runs = os.environ.get("BRAMBLE_SPEED_RUNS", "jit,nojit").split(",")
    envs = {"jit": "JSC_verboseExecutablePoolAllocation=1", "nojit": "JSC_useJIT=false JSC_verboseExecutablePoolAllocation=1"}
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "browser-speed-shots")))
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-speed-")
    www, docs = os.path.join(tmp, "www"), os.path.join(tmp, "docs")
    os.makedirs(docs)
    write_pages(www)
    server = Server(www)
    url = f"http://10.0.2.2:{server.port}/"
    server.base = url
    with open(os.path.join(docs, "browser-speed.txt"), "w") as f:
        f.write("speed pages are served by the host\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"docs={docs}"] + parts, check=True)
    key = os.path.join(tmp, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = bt.repo.public_key(bt.repo.read_key(key)).hex()
    with open(os.path.join(tmp, "recipes"), "w") as f:
        for p in bt.PACKAGES:
            version = open(os.path.join(pkgs, p + ".version")).read().strip()
            f.write(f"{p} {version} {os.path.join(pkgs, p + ('.app' if p == 'cog' else '.pkg'))} {bt.SUMMARIES[p]}\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", os.path.join(tmp, "recipes"), www, key, "100", "--info", os.path.join(HERE, "..", "sdk", "package-info.txt")], check=True, capture_output=True)
    sd = os.path.join(tmp, "sd.img")
    bt.card(sd)
    g = pkgapp.Guest(qemu + ["-drive", f"if=sd,format=raw,file={sd}"], tmp, shots)
    results = {}
    try:
        g.expect("desktop: ", "the desktop did not start", 180)
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "login failed")
        term = [int(v) for v in g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open")]
        end = time.time() + 120
        while b"dhcp: eth0 received an acknowledgement" not in g.out or b"wayland: listening on /run/user/0/wayland-0" not in g.out:
            assert time.time() < end, "no DHCP lease or no Wayland bridge"
            g.pump(None, 0.5)
        g.serial("root\n")
        g.pump(None, 0.5)
        g.serial("root\n")
        g.pump(None, 1.0)
        g.shell(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not take the test repository")
        g.serial("pkg install browser; echo st=$?\n")
        st = g.expect_re(r"st=(\d+)", "pkg install browser did not finish", 1200)[0]
        assert st == "0", f"pkg install browser ended with status {st}"
        sp = Speed(g)
        for label in runs:
            run_once(g, server, term, label, envs.get(label, ""), results, sp)
    finally:
        g.close()
        server.release()
        server.httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    out = os.environ.get("BRAMBLE_SPEED_JSON")
    if out:
        with open(out, "w") as f:
            json.dump(results, f, indent=1, default=str)
    print("\nRESULTS " + json.dumps({k: {p: v for p, v in r.items() if p not in ("memory", "whole")} for k, r in results.items()}))


if __name__ == "__main__":
    main()
