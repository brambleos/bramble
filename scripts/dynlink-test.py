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
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

FOO = """const char *foo_where(void) { return FOO_WHERE; }
int foo(int x) { return x * 3; }
"""

HELLO = """#include <errno.h>
#include <stdio.h>
#include <string.h>
int foo(int);
const char *foo_where(void);
int main(int argc, char **argv) {
    printf("dynhello foo %d from %s\\n", foo(14), foo_where());
    if (argc > 1) {
        FILE *f = fopen(argv[1], "r");
        printf("dynhello open %s: %s\\n", argv[1], f ? "allowed" : strerror(errno));
    }
    return 0;
}
"""

HOST = """#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    if (argc < 2)
        return 1;
    void *h = dlopen(argv[1], RTLD_NOW);
    if (!h) {
        printf("dlopen failed: %s\\n", dlerror());
        return 2;
    }
    int (*answer)(int) = (int (*)(int))dlsym(h, "plugin_answer");
    void *missing = dlsym(h, "no_such_symbol");
    printf("plugin answer %d, missing symbol %s\\n", answer ? answer(6) : -1, missing ? "found" : "not found");
    printf("dlclose %d\\n", dlclose(h));
    return 0;
}
"""

PLUGIN = """#include <stdio.h>
#include <stdlib.h>
static int base;
__attribute__((constructor)) static void start(void) { base = 100; }
int plugin_answer(int x) {
    char text[16];
    snprintf(text, sizeof text, "%d", x);
    return atoi(text) * 7 + base;
}
"""

TEXTREL = """int textrel_value = 5;
__asm__(".text\\n.p2align 3\\n.globl textrel_slot\\ntextrel_slot:\\n.quad textrel_value\\n");
int plugin_answer(int x) { return x + textrel_value; }
#ifdef MAIN
int main(void) { return plugin_answer(1); }
#endif
"""

REFUSED = "refused, libraries load only from /lib, /usr/lib and the program's own folder"

CHECKS = [
    ("/lib/ld-musl-aarch64.so.1", ["musl libc (aarch64)", "Dynamic Program Loader"], 1),
    ("dyn-hello", ["dynhello foo 42 from /usr/lib"], 0),
    ("dyn-static", ["dynhello foo 42 from a static build"], 0),
    ("ldd /usr/bin/dyn-hello", ["/lib/ld-musl-aarch64.so.1 (0x", "libfoo.so => /usr/lib/libfoo.so (0x", "libc.so => /lib/ld-musl-aarch64.so.1 (0x"], 0),
    ("dyn-plugin /usr/lib/dynlink/plugin.so", ["plugin answer 142, missing symbol not found", "dlclose 0"], 0),
    ("echo private > /root/private", [], 0),
    ("dyn-hello /root/private", ["dynhello foo 42 from /usr/lib", "dynhello open /root/private: allowed"], 0),
    ("dynhello /root/private", ["dynhello foo 42 from /usr/lib", "dynhello open /root/private: Permission denied"], 0),
    ("mkdir -p /root/dl && cp /usr/bin/dyn-hello /usr/bin/dyn-origin /usr/share/dynlink/libfoo.so /root/dl/ && chmod 755 /root/dl/dyn-hello /root/dl/dyn-origin", [], 0),
    ("/root/dl/dyn-origin", ["dynhello foo 42 from its own folder"], 0),
    ("ldd /root/dl/dyn-origin", ["libfoo.so => /root/dl/libfoo.so (0x"], 0),
    ("LD_LIBRARY_PATH=/root/dl /root/dl/dyn-hello", ["dynhello foo 42 from its own folder"], 0),
    ("chmod 4755 /root/dl/dyn-hello", [], 0),
    ("LD_LIBRARY_PATH=/root/dl /root/dl/dyn-hello", ["dynhello foo 42 from /usr/lib"], 0),
    ("LD_PRELOAD=/root/dl/libfoo.so /root/dl/dyn-hello", ["dynhello foo 42 from /usr/lib"], 0),
    ("cp /usr/lib/dynlink/plugin.so /usr/share/dynlink/libfoo.so /tmp/", [], 0),
    ("dyn-plugin /tmp/plugin.so", [f"/tmp/plugin.so: {REFUSED}", "dlopen failed: Error loading shared library /tmp/plugin.so: Permission denied"], 2),
    ("LD_LIBRARY_PATH=/tmp dyn-hello", [f"/tmp/libfoo.so: {REFUSED}", "Error loading shared library libfoo.so: Permission denied"], 127),
    ("dyn-plugin /usr/lib/dynlink/libtextrel.so", ["refused, it has text relocations", "dlopen failed"], 2),
    ("dyn-textrel", ["cannot run this ELF program: it has text relocations"], 126),
]


def build(env, work):
    src = os.path.join(work, "src")
    os.makedirs(src)
    for name, text in (("foo.c", FOO), ("hello.c", HELLO), ("host.c", HOST), ("plugin.c", PLUGIN), ("textrel.c", TEXTREL)):
        with open(os.path.join(src, name), "w") as f:
            f.write(text)
    usr = os.path.join(work, "usr")
    for d in ("bin", "lib/dynlink", "share/dynlink"):
        os.makedirs(os.path.join(usr, d))
    cc = env["CC"]

    def run(*args):
        subprocess.run([cc, "-O2", *args], env=env, cwd=src, check=True)

    run("-shared", "-fPIC", '-DFOO_WHERE="/usr/lib"', "foo.c", "-o", os.path.join(usr, "lib", "libfoo.so"))
    run("-shared", "-fPIC", '-DFOO_WHERE="its own folder"', "foo.c", "-o", os.path.join(usr, "share", "dynlink", "libfoo.so"))
    run("-dynamic", "hello.c", "-L" + os.path.join(usr, "lib"), "-lfoo", "-o", os.path.join(usr, "bin", "dyn-hello"))
    run("-dynamic", "hello.c", "-L" + os.path.join(usr, "lib"), "-lfoo", "-Wl,-rpath,$ORIGIN", "-o", os.path.join(usr, "bin", "dyn-origin"))
    run("-dynamic", "host.c", "-o", os.path.join(usr, "bin", "dyn-plugin"))
    run("-shared", "-fPIC", "plugin.c", "-o", os.path.join(usr, "lib", "dynlink", "plugin.so"))
    run("-shared", "-fPIC", "-Wl,-z,notext", "textrel.c", "-o", os.path.join(usr, "lib", "dynlink", "libtextrel.so"))
    run("-dynamic", "-DMAIN", "-Wl,-z,notext", "textrel.c", "-o", os.path.join(usr, "bin", "dyn-textrel"))
    run('-DFOO_WHERE="a static build"', "hello.c", "foo.c", "-o", os.path.join(usr, "bin", "dyn-static"))
    return usr


def main():
    tool, pack, ldso, cpio, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5:]
    env = dict(os.environ)
    for line in subprocess.run([tool, "env"], capture_output=True, text=True, check=True).stdout.splitlines():
        m = re.match(r"export (\w+)='(.*)'$", line)
        if m:
            env[m.group(1)] = m.group(2)
    work = tempfile.mkdtemp(prefix="bramble-dynlink-")
    try:
        usr = build(env, work)
        apps = os.path.join(work, "apps")
        os.makedirs(apps)
        subprocess.run([pack, os.path.join(usr, "bin", "dyn-hello"), os.path.join(apps, "dynhello.app"), "--name", "dynhello", "--version", "1.0"], check=True)
        subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"lib/ld-musl-aarch64.so.1={ldso}", f"usr=@{usr}", f"apps={apps}"], check=True)
    finally:
        shutil.rmtree(work)
    g = at.Guest(qemu)
    try:
        if not g.wait(rb"bramble login: ", 120, 0):
            at.fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 20, 0):
            at.fail("root could not log in over serial")
        for command, expect, status in CHECKS:
            g.check(command, expect, status)
    finally:
        g.close()
    print("\nPASS: a program linked against libc.so and libfoo.so, a static PIE beside it, ldd, dlopen and dlsym of a plugin, "
          "manifest permissions in a dynamic app, $ORIGIN and the program's own folder, a setuid program ignoring "
          "LD_LIBRARY_PATH and LD_PRELOAD, libraries outside /lib, /usr/lib and the program's folder refused, and text relocations refused")


if __name__ == "__main__":
    main()
