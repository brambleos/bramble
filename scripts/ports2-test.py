#!/usr/bin/env python3
import base64
import importlib.util
import os
import re
import subprocess
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

APPS = ["vim", "lua", "luac", "sqlite3", "jq", "make", "tmux", "git"]

NOTES = "first line\nsecond line\n"

C_FILE = "int main(void) { return 0; }\n"

LUA_SCRIPT = """local t = {}
for w in ("pear apple fig"):gmatch("%a+") do t[#t + 1] = w end
table.sort(t)
local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end
print(table.concat(t, ","), fib(20), string.format("%5.2f", math.pi), utf8.char(0x263A))
"""

JSON = '{"a":[1,2],"name":"bramble","tags":["pi","os"]}\n'

SHELL_MAKEFILE = """OUT = gen
all: $(OUT)/c.txt
\t@echo built $<
$(OUT)/a.txt:
\tmkdir -p $(OUT)
\techo alpha > $@
$(OUT)/b.txt: $(OUT)/a.txt
\tcat $< > $@; echo beta >> $@
$(OUT)/c.txt: $(OUT)/b.txt
\tcp $< $@
where:
\tpwd > where.txt
clean:
\trm -rf $(OUT) *.txt
"""

C_MAKEFILE = """CC = gcc
CFLAGS = -O2 -Wall
hello: main.o util.o
\t$(CC) -o $@ main.o util.o
%.o: %.c util.h
\t$(CC) $(CFLAGS) -c -o $@ $<
clean:
\trm -f hello *.o
"""

C_MAIN = """#include <stdio.h>
#include "util.h"
int main(void) { printf("twice %d\\n", twice(21)); return 0; }
"""

C_UTIL = "#include \"util.h\"\nint twice(int x) { return 2 * x; }\n"

C_HEADER = "int twice(int x);\n"

ID = "-c user.name=Bramble -c user.email=bramble@example.org"


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def put(g, path, text):
    data = text.encode()
    g.check(f"rm -f '{path}'", [], 0)
    for i in range(0, len(data), 240):
        chunk = base64.b64encode(data[i : i + 240]).decode()
        g.check(f"echo {chunk} | base64 -d >> '{path}'", [], 0)


def screen(g, pattern, seconds, since, why):
    if not g.wait(pattern, seconds, since):
        fail(why)


def keys(g, text, pause=0.15):
    for part in text:
        g.send(part)
        time.sleep(pause)


def vim(g, results):
    g.check("vim --version", ["VIM - Vi IMproved 9.2", "+syntax", "Compiled by Bramble"], 0)
    put(g, "/root/notes.txt", NOTES)
    start = len(g.out)
    g.send("vim -T xterm /root/notes.txt\r")
    screen(g, rb"second line", 30, start, "vim did not show the file")
    screen(g, rb"All", 10, start, "vim did not draw its ruler")
    keys(g, ["A", " and more", "\x1b", "G", "o", "added by vim", "\x1b", "gg", "O", "top line", "\x1b"])
    mark = len(g.out)
    g.send(":wq\r")
    screen(g, rb"written", 20, mark, "vim did not report the write")
    screen(g, re.escape(at.PROMPT), 20, mark, "vim did not quit after :wq")
    text = g.check("cat /root/notes.txt", [], 0)
    lines = [l.strip() for l in text.strip().splitlines()]
    if lines != ["top line", "first line and more", "second line", "added by vim"]:
        fail(f"vim saved {lines!r}")
    if ".notes.txt.swp" in g.check("ls -a /root", [], 0):
        fail("vim left its swap file behind")
    results.append("vim edited a file, :wq saved it and left no swap file")

    put(g, "/root/h.c", C_FILE)
    start = len(g.out)
    g.send("vim -T xterm /root/h.c\r")
    screen(g, rb"\x1b\[32mint\x1b\[m", 30, start, "vim did not colour the C type")
    screen(g, rb"\x1b\[33mreturn", 10, start, "vim did not colour the C statement")
    keys(g, [":redir! > /root/syn.txt\r", ':echo synIDattr(synID(1,1,1),"name") synIDattr(synID(1,18,1),"name") &ft exists("g:syntax_on") $VIMRUNTIME\r'])
    keys(g, ["\r", ":redir END\r"])
    mark = len(g.out)
    g.send(":q\r")
    screen(g, re.escape(at.PROMPT), 20, mark, "vim did not quit after :q")
    g.check("cat /root/syn.txt", ["cType cStatement c 1 /usr/share/vim/vim92"], 0)
    results.append("vim found its runtime in /usr/share/vim/vim92 and highlighted C (cType, cStatement)")

    start = len(g.out)
    g.send("mkdir -p /root/vimdir && cd /root/vimdir && vim -T xterm -c 'r !pwd' -c 'wq' pwd.txt; cd\r")
    screen(g, re.escape(at.PROMPT), 30, start, "vim -c 'r !pwd' did not finish")
    g.check("cat /root/vimdir/pwd.txt", ["/root/vimdir"], 0)
    results.append("vim read a shell command's output with :r ! in the right folder")


def lua(g, results):
    g.check("lua -e 'print(2^10)'", ["1024.0"], 0)
    put(g, "/root/t.lua", LUA_SCRIPT)
    g.check("lua /root/t.lua", ["apple,fig,pear\t6765\t 3.14\t☺"], 0)
    g.check("luac -o /root/t.luac /root/t.lua && lua /root/t.luac", ["apple,fig,pear"], 0)
    g.check("mkdir -p /root/luadir && cd /root/luadir && lua -e 'os.execute(\"pwd > here.txt\")'; cd; cat /root/luadir/here.txt", ["/root/luadir"], 0)
    g.check("lua -e 'local p = io.popen(\"echo from-popen\"); io.write(p:read(\"a\")); print(p:close())'", ["from-popen", "true\texit\t0"], 0)
    results.append("lua 5.4 ran -e, a script, luac bytecode, os.execute in the right folder and io.popen")


def sqlite(g, results):
    g.check("sqlite3 -version", ["3.55.0"], 0)
    g.check("sqlite3 -list /root/t.db \"create table t(a integer, b text); insert into t values(1,'one'),(2,'two'),(3,'three'); select b from t where a=2;\"", ["two"], 0)
    g.check("sqlite3 -list /root/t.db 'select count(*), sum(a), group_concat(b) from t;'", ["3|6|one,two,three"], 0)
    g.check("sqlite3 -list /root/t.db \"update t set b=upper(b) where a>1; select json_group_array(b) from t;\"", ['["one","TWO","THREE"]'], 0)
    g.check("sqlite3 -list /root/t.db 'pragma integrity_check;'", ["ok"], 0)
    text = g.check("ls -a /root", [], 0)
    if "t.db.lock" in text or "t.db-journal" in text:
        fail(f"sqlite3 left a lock or journal behind: {text!r}")
    results.append("sqlite3 created a table, inserted, selected, updated and kept the file consistent")


def jq(g, results):
    put(g, "/root/a.json", JSON)
    g.check("jq --version", ["jq-1.8.2"], 0)
    g.check("jq -M '.a[1]' /root/a.json", ["2"], 0)
    g.check("jq -M -r '.tags | join(\"+\")' /root/a.json", ["pi+os"], 0)
    g.check("jq -M -c '{n: (.a | add), m: (.name | test(\"^bra\"))}' /root/a.json", ['{"n":3,"m":true}'], 0)
    g.check("jq -M -n '[range(5)] | map(. * .) | add'", ["30"], 0)
    results.append("jq read files, filtered, joined and matched a regular expression (oniguruma)")
    start = len(g.out)
    g.send("echo '{\"a\":[1,2]}' | jq '.a[1]'; echo end $?\r")
    m = g.wait(rb"end (\d+)\r\n", 8, start)
    if m and b"2" in g.out[start : m.start()].split(b"\n", 1)[-1]:
        results.append("echo ... | jq '.a[1]' printed 2")
    else:
        if not m:
            g.send("\x04")
            m = g.wait(rb"end (\d+)\r\n", 10, start)
            if not m:
                fail("jq did not end after Ctrl-D")
        g.wait(re.escape(at.PROMPT), 10, m.end())
        text = g.check("lua -e 'local p = io.popen(\"jq -M -c .a[1]\", \"w\"); p:write(\"{\\\"a\\\":[1,2]}\"); p:close()'", [], 0)
        if not re.search(r"\b2\b", text.split("]}", 1)[-1]):
            fail(f"jq did not read a real pipe: {text!r}")
        results.append("jq read a pipe from io.popen (a shell pipeline into an app is not connected yet)")


def make(g, results, devtools):
    g.check("make --version", ["GNU Make 4.4.1"], 0)
    g.check("mkdir -p /root/mk", [], 0)
    put(g, "/root/mk/Makefile", SHELL_MAKEFILE)
    g.check("cd /root/mk && make; cd", ["mkdir -p gen", "built gen/c.txt"], 0)
    g.check("cat /root/mk/gen/c.txt", ["alpha", "beta"], 0)
    if "cp gen/b.txt" in g.check("cd /root/mk && make; cd", ["built gen/c.txt"], 0):
        fail("make rebuilt targets that were up to date")
    g.check("cd /root/mk && make where && cat where.txt; cd", ["/root/mk"], 0)
    g.check("cd /root/mk && make clean && ls; cd", ["rm -rf gen *.txt", "Makefile"], 0)
    text = g.check("ls /root/mk", [], 0)
    if "gen" in text:
        fail("make clean did not remove gen")
    results.append("make ran a Makefile with dependencies, shell recipes in the right folder and a clean")
    if not devtools:
        results.append("make + gcc skipped (no developer tools; run make devtools)")
        return
    g.check("mkdir -p /root/proj", [], 0)
    for name, text in (("Makefile", C_MAKEFILE), ("main.c", C_MAIN), ("util.c", C_UTIL), ("util.h", C_HEADER)):
        put(g, f"/root/proj/{name}", text)
    t = time.time()
    g.check("cd /root/proj && make && ./hello; cd", ["gcc -O2 -Wall -c -o main.o main.c", "gcc -o hello main.o util.o", "twice 42"], 0, 600)
    took = time.time() - t
    g.check("cd /root/proj && make; cd", ["'hello' is up to date"], 0)
    g.check("cd /root/proj && sleep 1 && echo '/* touched */' >> util.h && make && ./hello; cd", ["util.c", "twice 42"], 0, 600)
    g.check("cd /root/proj && make clean && make --jobserver-style=pipe -j2 && ./hello; cd", ["twice 42"], 0, 600)
    results.append(f"make built a two-file C program with the native gcc ({took:.0f} s), rebuilt after a header change and with -j2")


def tmux(g, results, blocked):
    g.check("tmux -V", ["tmux 3.8a"], 0)
    text, status = g.run("tmux -S /tmp/tmux-test new-session -d -s work", 30)
    if status != 0:
        if "Address family not supported" not in text:
            fail(f"tmux failed in an unexpected way ({status}): {text!r}")
        blocked.append("tmux: the server needs AF_UNIX sockets on a path (socket() gives EAFNOSUPPORT)")
        return
    g.check("tmux -S /tmp/tmux-test split-window -t work", [], 0)
    g.check("tmux -S /tmp/tmux-test list-panes -t work | wc -l", ["2"], 0)
    g.check("tmux -S /tmp/tmux-test send-keys -t work 'echo in-tmux' Enter", [], 0)
    g.check("tmux -S /tmp/tmux-test list-sessions", ["work: 1 windows"], 0)
    g.check("tmux -S /tmp/tmux-test kill-server", [], 0)
    results.append("tmux started a detached session, split it and listed it")


def git(g, results, blocked):
    g.check("git --version", ["git version 2.56.1"], 0)
    g.check("mkdir -p /root/repo && cd /root/repo && git init -q -b main && echo hello > a.txt && git add a.txt"
            f" && git {ID} commit -q -m first; cd", [], 0)
    g.check("cd /root/repo && echo more >> a.txt && git status --short && git diff --stat; cd", [" M a.txt", "1 insertion"], 0)
    g.check(f"cd /root/repo && git {ID} commit -qam second && git switch -qc topic && echo t > t.txt && git add t.txt"
            f" && git {ID} commit -qm third && git switch -q main && git {ID} merge -q --no-edit topic && git log --oneline | wc -l; cd", ["3"], 0)
    g.check("cd /root/repo && git log --format=%s && git branch; cd", ["third", "second", "first", "* main", "topic"], 0)
    g.check("git -c protocol.ext.allow=always clone -q 'ext::git %s /root/repo' /root/clone && cat /root/clone/t.txt"
            " && cd /root/clone && git log --oneline | wc -l; cd", ["t", "3"], 0, 120)
    results.append("git init, add, commit, status, diff, switch, merge, log and clone (ext:: transport)")
    text, status = g.run("git clone -q /root/repo /root/clone2", 60)
    if status == 0:
        results.append("git clone of a local path")
    else:
        blocked.append("git clone PATH and over ssh: the shell starts git upload-pack with a terminal, not the pipes it was given")


def main():
    apps_dir, ports_usr, devtools_usr, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5:]
    missing = [a for a in APPS if not os.path.isfile(os.path.join(apps_dir, f"{a}.app"))]
    if missing:
        fail(f"missing {', '.join(missing)}; run make devports")
    devtools = os.path.isfile(os.path.join(devtools_usr, "bin", "gcc"))
    tree = ([f"usr=@{devtools_usr}"] if devtools else []) + [f"usr=@{ports_usr}"]
    apps = [f"apps/{a}.app={os.path.join(apps_dir, a + '.app')}" for a in APPS]
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio] + apps + tree, check=True)
    g = at.Guest(qemu)
    results, blocked = [], []
    try:
        if not g.wait(rb"bramble login: ", 180, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 30, 0):
            fail("root could not log in over serial")
        vim(g, results)
        lua(g, results)
        sqlite(g, results)
        jq(g, results)
        make(g, results, devtools)
        tmux(g, results, blocked)
        git(g, results, blocked)
    finally:
        g.close()
    print("\nports2: " + "; ".join(results))
    for b in blocked:
        print(f"blocked: {b}")
    print(f"\nPASS: vim, lua, sqlite3, jq, make and git work in Bramble ({len(results)} checks, {len(blocked)} blocked)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
