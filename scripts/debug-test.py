#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

PROGRAMS = ["hello", "prog", "loop", "crash", "attach", "check"]
SOURCES = "/usr/src/debug"
USER = 1000


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def build(pack, src, stage):
    shutil.rmtree(stage, ignore_errors=True)
    bin_dir = os.path.join(stage, "usr", "bin")
    keep = os.path.join(stage, "usr", "src", "debug")
    os.makedirs(bin_dir)
    os.makedirs(keep)
    os.makedirs(os.path.join(stage, "apps"))
    flags = ["-target", "aarch64-linux-musl", "-fPIE", "-pie", "-g", "-O0", "-fno-sanitize=undefined", f"-fdebug-prefix-map={src}={SOURCES}"]
    for name in PROGRAMS + ["deny"]:
        out = os.path.join(stage, name) if name == "deny" else os.path.join(bin_dir, name)
        subprocess.run(["zig", "cc"] + flags + ["-o", out, f"{name}.c"], cwd=src, check=True)
        shutil.copy(os.path.join(src, f"{name}.c"), keep)
    subprocess.run([pack, os.path.join(stage, "deny"), os.path.join(stage, "apps", "ptrace-deny.app"), "--name", "ptrace-deny", "--version", "1.0", "--permissions", "accounts,home,shell"], check=True)
    lib_dir = os.path.join(stage, "usr", "lib")
    os.makedirs(lib_dir)
    subprocess.run(["zig", "cc"] + flags[:2] + ["-fPIC", "-shared"] + flags[4:] + ["-o", os.path.join(lib_dir, "libscale.so"), "scale.c"], cwd=src, check=True)
    subprocess.run(["zig", "cc"] + flags + ["-dynamic", "-o", os.path.join(bin_dir, "dyn"), "dyn.c", "-L" + lib_dir, "-lscale"], cwd=src, check=True)
    for name in ["scale", "dyn"]:
        shutil.copy(os.path.join(src, f"{name}.c"), keep)


def strace(g, results):
    text = g.check("strace /usr/bin/hello", ["hello from a traced program"], 0, 120)
    for want in [r'execve\("/usr/bin/hello", \["/usr/bin/hello"\], .*\) += 0', r'openat\(AT_FDCWD, "/root/traced.txt", O_WRONLY\|O_CREAT\|O_TRUNC.*, 0644\) += 3', r'write\(3, "traced\\n", 7\) += 7', r"close\(3\) += 0", r"exit_group\(0\) += \?", r"\+\+\+ exited with 0 \+\+\+"]:
        if not re.search(want, text):
            fail(f"strace did not show {want!r}")
    results.append("strace showed execve, openat, write, close and exit_group of a C program")
    text = g.check("strace -f -e trace=execve,wait4,exit_group /usr/bin/hello fork", ["total 14", "ended with 0"], 0, 120)
    for want in [r'\[pid +\d+\] execve\("/usr/bin/prog", \["prog", "3"\]', r"\[pid +\d+\] \+\+\+ exited with 0 \+\+\+", r"\[\{WIFEXITED\(s\) && WEXITSTATUS\(s\) == 0\}\], 0, NULL\) += \d+"]:
        if not re.search(want, text):
            fail(f"strace -f did not show {want!r}")
    results.append("strace -f followed a forked child through execve to its exit")


def quiet(text, what):
    for line in text.splitlines():
        if line.startswith(("warning:", "exec:")):
            fail(f"{what} warned: {line}")


def gdb(g, results):
    run = "gdb -batch -ex 'break square' -ex run -ex bt -ex 'print x' -ex next -ex 'print y' -ex step -ex step -ex 'print sum' -ex 'delete' -ex continue /usr/bin/prog"
    text = g.check(run, [], 0, 240)
    for want in ["Breakpoint 1 at", "Breakpoint 1, square (x=1) at prog.c:6", "#0  square (x=1) at prog.c:6", "#1  ", "in total (n=4) at prog.c:14", "#2  ", "in main (argc=1, argv=", "$1 = 1", "7\t    return y;", "$2 = 1", "total (n=4) at prog.c:13", "$3 = 1", "total 30", "exited normally"]:
        if want not in text:
            fail(f"gdb break/run/step/bt/print did not show {want!r}")
    quiet(text, "gdb")
    results.append("gdb set a breakpoint, ran the program, showed the backtrace, printed locals, stepped with next and step, and continued to the end")

    text = g.check("gdb -batch -ex 'break total' -ex run -ex 'stepi' -ex 'info registers pc' -ex 'list square' -ex kill /usr/bin/prog", [], 0, 240)
    for want in ["Breakpoint 1, total (n=4) at prog.c:12", "pc ", "5\t{", "6\t    int y = x * x;"]:
        if want not in text:
            fail(f"gdb stepi/list did not show {want!r}")
    results.append("gdb stepped one instruction and listed the source")

    text = g.check("attach", ["gdb exited with 0, target ended by signal 9"], 0, 240)
    for want in ["#0  ", "spin () at loop.c:", "#1  0x", "in main () at loop.c:", "$1 = 1", "<spin+", ") detached]"]:
        if want not in text:
            fail(f"gdb attach did not show {want!r}")
    quiet(text, "gdb attach")
    results.append("gdb attached to a running process, showed its backtrace and variables, and detached")


def cores(g, results):
    g.check("ulimit -c", ["0"], 0)
    g.check("rm -rf /cores; crash", ["about to crash"], 139)
    if re.search(r"^core\.\d+", g.check("ls /cores 2>&1; true", [], 0), re.M):
        fail("a core was written with RLIMIT_CORE 0")
    g.check("ulimit -c unlimited; ulimit -c", ["unlimited"], 0)
    text = g.check("crash", ["about to crash"], 139)
    m = re.search(r"core dumped to (/cores/core\.(\d+))", text)
    if not m:
        fail("the crash did not write a core")
    core = m.group(1)
    g.check(f"ls -l {core}", ["-rw-------"], 0)
    text = g.check(f"gdb -batch -ex bt -ex 'print n' -ex 'info registers pc' /usr/bin/crash {core}", [], 0, 240)
    for want in ["Core was generated by `/usr/bin/crash'", "Program terminated with signal SIGSEGV, Segmentation fault.", "#0  0x", "deeper (n=0) at crash.c:8", "deeper (n=1) at crash.c:10", "deeper (n=3) at crash.c:10", "main () at crash.c:17", "$1 = 0", "<deeper+"]:
        if want not in text:
            fail(f"gdb on the core did not show {want!r}")
    quiet(text, "gdb on the core")
    g.check("ulimit -c 0", [], 0)
    results.append(f"a crash wrote {core} only after ulimit -c unlimited, and gdb read its backtrace and variables")


def shared(g, results):
    text = g.check("gdb -batch -ex 'break main' -ex run -ex 'info sharedlibrary' -ex 'break scale' -ex continue -ex bt -ex 'print x' -ex kill /usr/bin/dyn", [], 0, 240)
    for want in ["Breakpoint 1, main (argc=1, argv=", "/lib/ld-musl-aarch64.so.1", "/usr/lib/libscale.so", "Breakpoint 2, scale (x=14) at scale.c:3", "#0  scale (x=14) at scale.c:3", "#1  ", "in main (argc=1, argv=", "$1 = 14"]:
        if want not in text:
            fail(f"gdb on a dynamically linked program did not show {want!r}")
    quiet(text, "gdb on a dynamically linked program")
    g.check("ulimit -c unlimited", [], 0)
    text = g.check("dyn crash", ["about to crash in a library"], 139)
    m = re.search(r"core dumped to (/cores/core\.\d+)", text)
    if not m:
        fail("the crash in a library did not write a core")
    text = g.check(f"gdb -batch -ex 'info sharedlibrary' -ex bt /usr/bin/dyn {m.group(1)}", [], 0, 240)
    for want in ["Program terminated with signal SIGSEGV", "/usr/lib/libscale.so", "#0  ", "scale_at (p=0x0) at scale.c:9", "#1  ", "in main (argc=2, argv="]:
        if want not in text:
            fail(f"gdb on the core of a dynamically linked program did not show {want!r}")
    quiet(text, "gdb on the core of a dynamically linked program")
    g.check("ulimit -c 0", [], 0)
    results.append("gdb listed the dynamic linker and libscale.so through r_debug, stopped in the library and showed the backtrace, live and from a core")


def checks(g, results):
    text = g.check("check", ["ptrace checks: 0 failed"], 0, 120)
    count = text.count("\nok ") + text.startswith("ok ")
    results.append(f"{count} ptrace checks passed (SEIZE, INTERRUPT, regsets, PEEK/POKE on text, single step, syscall stops, fork, clone, exec and exit events, process_vm_readv/writev, ATTACH, KILL, DETACH, signal stops)")


def permissions(g, results):
    text = g.check(f"ptrace-deny {USER}", [], 0, 60)
    for want in ["root attaches to its own child: allowed", f"uid {USER} attaches to a root process: Operation not permitted", f"uid {USER} attaches to a process that dropped root: Operation not permitted", f"uid {USER} attaches to its own process: allowed"]:
        if want not in text:
            fail(f"the permission check did not show {want!r}")
    results.append("a non-root user could not attach to root or to a process that changed its user, but could attach to its own")


def main():
    pack, ldso, apps_dir, ports_usr, src, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], os.path.abspath(sys.argv[5]), sys.argv[6], sys.argv[7:]
    for app in ["gdb", "strace"]:
        if not os.path.isfile(os.path.join(apps_dir, f"{app}.app")):
            fail(f"missing {app}.app; run make strace gdb")
    stage = os.path.join(os.path.dirname(os.path.abspath(cpio)), "debug-test")
    build(pack, src, stage)
    apps = [f"apps/{a}.app={os.path.join(apps_dir, a + '.app')}" for a in ["gdb", "strace"]]
    apps.append(f"apps/ptrace-deny.app={os.path.join(stage, 'apps', 'ptrace-deny.app')}")
    trees = [f"usr=@{os.path.join(stage, 'usr')}", f"lib/ld-musl-aarch64.so.1={ldso}"] + ([f"usr=@{ports_usr}"] if os.path.isdir(ports_usr) else [])
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio] + apps + trees, check=True)
    g = at.Guest(qemu)
    results = []
    started = time.time()
    try:
        if not g.wait(rb"bramble login: ", 180, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 30, 0):
            fail("root could not log in over serial")
        checks(g, results)
        permissions(g, results)
        strace(g, results)
        gdb(g, results)
        cores(g, results)
        shared(g, results)
    finally:
        g.close()
    print("\ndebug: " + "; ".join(results))
    print(f"\nPASS: ptrace, strace, gdb and core dumps work in Bramble ({len(results)} checks, {time.time() - started:.0f} s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
