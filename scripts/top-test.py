#!/usr/bin/env python3
import importlib.util
import os
import re
import sys

spec = importlib.util.spec_from_file_location("commands2", os.path.join(os.path.dirname(os.path.abspath(__file__)), "commands2-test.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)

PROMPT = "root@bramble:~# "


def run(g, command, seconds=30):
    start = len(g.out)
    g.write(command + "\r")
    if not g.pump(PROMPT, seconds, start):
        g.fail(f"no prompt after {command!r}")
    end = g.out.index(PROMPT.encode(), start)
    region = g.out[start:end].decode(errors="replace")
    lines = region.split("\r\n")
    return lines[1:-1]


def need(g, cond, why, got):
    if not cond:
        g.fail(f"{why}: got {got!r}")


def checks(g):
    lines = run(g, "ps")
    need(g, lines and lines[0] == "    PID TTY          TIME CMD", "ps header", lines)
    shells = [l for l in lines[1:] if re.fullmatch(r"\s+\d+ tty1\s+\d\d:\d\d:\d\d sh", l)]
    need(g, len(shells) == 1, "ps lists this shell once", lines)
    need(g, not any(l.endswith(" kernel") for l in lines), "plain ps leaves out the kernel", lines)

    lines = run(g, "ps -e")
    need(g, any(re.fullmatch(r"\s+1 \?\s+\d\d:\d\d:\d\d kernel", l) for l in lines), "ps -e lists the kernel as PID 1", lines)

    lines = run(g, "ps -ef")
    need(g, lines[0].split() == ["UID", "PID", "PPID", "C", "STIME", "TTY", "TIME", "CMD"], "ps -ef header", lines)
    sh = [l.split() for l in lines[1:] if l.split()[-1] == "sh"]
    need(g, sh and sh[0][0] == "root" and sh[0][2] == "1", "the shell belongs to root and its parent is PID 1", lines)

    lines = run(g, "ps aux")
    need(g, lines[0].split()[:4] == ["USER", "PID", "%CPU", "%MEM"], "ps aux header", lines)

    lines = run(g, "uptime")
    need(g, len(lines) == 1 and re.search(r"up .*,\s+1 user,\s+load average: \d+\.\d\d, \d+\.\d\d, \d+\.\d\d$", lines[0]), "uptime counts the logged-in user and shows real load", lines)

    lines = run(g, "top -b -n 2 -d 0.3")
    text = "\n".join(lines)
    need(g, text.count("top - ") == 2, "top -b -n 2 prints two frames", lines)
    need(g, re.search(r"^Tasks:\s+\d+ total,\s+\d+ running,\s+\d+ sleeping", text, re.M), "top task line", lines)
    m = re.search(r"^%Cpu\(s\):\s+([\d.]+) us,\s+([\d.]+) sy,\s+0.0 ni,\s+([\d.]+) id", text, re.M)
    need(g, m and abs(sum(float(x) for x in m.groups()) - 100.0) < 0.25, "user, system and idle add up to 100%", lines)
    need(g, re.search(r"^MiB Mem :\s+[\d.]+ total", text, re.M), "top memory line", lines)
    need(g, re.search(r"^\s+PID USER\s+PR\s+NI\s+VIRT\s+RES\s+SHR S\s+%CPU\s+%MEM\s+TIME\+ COMMAND$", text, re.M), "top column header", lines)
    need(g, re.search(r"^\s+1 root\s+20\s+0\s+\d+\s+\d+\s+0 [RS]\s+[\d.]+\s+[\d.]+\s+\d+:\d\d\.\d\d kernel$", text, re.M), "top lists the kernel", lines)

    lines = run(g, "top -b -n 1 -d 0.2 -1")
    cores = [l for l in lines if re.match(r"%Cpu\d+\s*:", l)]
    need(g, len(cores) == 4, "top -1 shows one line per core", lines)

    lines = run(g, "top -b -n 1 | head -1")
    need(g, len(lines) == 1 and lines[0].startswith("top - "), "top goes to batch mode in a pipe", lines)

    lines = run(g, "top -d x")
    need(g, lines == ["top: bad delay interval 'x'"], "top rejects a bad delay", lines)

    lines = run(g, "htop | cat")
    need(g, lines == ["htop: this program needs a terminal; use top -b to print the process list"], "htop refuses a pipe", lines)

    start = len(g.out)
    g.write("htop -d 2\r")
    g.expect("Load average:", "htop did not draw its header", 20, start)
    g.expect("F10Quit", "htop did not draw its key bar", 20, start)
    frame = g.out[start:].decode(errors="replace")
    need(g, re.search(r"\b0\[", frame) and re.search(r"\b3\[", frame), "htop draws a meter for each of the four cores", frame[-600:])
    need(g, " Mem[" in frame and " Swp[" in frame, "htop draws memory and swap meters", frame[-600:])
    mark = len(g.out)
    g.write("M")
    g.expect("sorted by MEM%", "M sorts htop by memory", 10, mark)
    mark = len(g.out)
    g.write("q")
    g.expect(PROMPT, "q did not leave htop", 10, mark)

    start = len(g.out)
    g.write("top\r")
    g.expect("%Cpu(s):", "interactive top did not draw", 20, start)
    mark = len(g.out)
    g.write("\x03")
    g.expect(PROMPT, "Ctrl-C did not leave top", 10, mark)


def main():
    g = base.Guest(sys.argv[1:])
    try:
        g.login()
        checks(g)
        g.finish()
    finally:
        g.close()
    print()
    print("PASS: ps, ps -e/-ef/aux, uptime with load, top batch and live, top -1 per core, htop meters, sort and quit on virt")
    return 0


if __name__ == "__main__":
    sys.exit(main())
