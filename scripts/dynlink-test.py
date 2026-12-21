#!/usr/bin/env python3
# Dynamic linking on the Wyse, the counterpart of the aarch64 test in this file.
#
# The guest is the test kernel through scripts/wyse-run.py, whose stick carries the
# bramble-firmware.cpio this script builds: the same /lib/ld-musl-x86_64.so.1 the
# usbstick rule puts on the real stick (the muslx86 port's musl 1.2.5, the version
# zig 0.17 links against), and test programs built with `zig cc -target
# x86_64-linux-musl`, the same toolchain as every other x86_64 program on the
# stick. The aarch64 flow (gcc from the card, /lib/ld-musl-aarch64.so.1) is
# unchanged and stays BOARD=virt.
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

REFUSED = "refused, the path is not trusted"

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
    if (!answer) {
        printf("dlsym failed: %s\\n", dlerror());
        return 3;
    }
    printf("plugin answer %d, missing symbol %s\\n", answer(71),
           dlsym(h, "plugin_missing") ? "found" : "not found");
    printf("dlclose %d\\n", dlclose(h));
    return 0;
}
"""

PLUGIN = """int plugin_answer(int x) { return x * 2; }
"""

TEXTREL = """__attribute__((naked)) void trampoline(void) {
    __asm__ volatile("movq 0x0000000000000000(%rip), %rax; ret;");
}
#ifdef MAIN
#include <stdio.h>
int main(void) { printf("dyn-textrel: should never run\\n"); return 0; }
#else
void *probe(void) { return (void *)trampoline; }
#endif
"""

# The C++ pair: a shared library and a program that links against it, so the check is the
# full C++ dynamic path (the dynamic symbol table with the mangled names, the C++ runtime
# symbols in libc, the C++ ABI the C++ standard library was built against).
# The C++ pair: a shared library whose functions are not extern "C", so the program's
# dynamic symbol table carries the mangled names, and the library's C++ runtime work
# (the std::string it builds) runs against the dynamic libc's malloc.
CPPFOO = """#include <string>
std::string greet_cpp(const char *name) { return std::string("cpp hello: ") + name; }
int sum_cpp(int a, int b) { return a + b; }
"""

CPPHELLO = """#include <stdio.h>
#include <string>
std::string greet_cpp(const char *);
int sum_cpp(int, int);
int main(void) {
    printf("%s %d\\n", greet_cpp("wyse").c_str(), sum_cpp(7, 35));
    return 0;
}
"""

# A program whose NEEDED list names a library the stick does not carry: the loader must
# refuse it with a clear error, the way a glibc program on any Linux does.
MISSING = """#include <stdio.h>
extern int missing_answer(void);
int main(void) {
    printf("missing answer %d\\n", missing_answer());
    return 0;
}
"""

MISSINGLIB = """int missing_answer(void) { return 3; }
"""

# The Wyse's ldd. The Pi's card has none of its own: its /usr/bin/ldd is the musl loader
# itself, which has a built-in ldd mode. This small static program gives the Wyse the same
# command with the same output shape, reading the program's ELF directly and walking the
# loader's search order: RPATH, LD_LIBRARY_PATH, RUNPATH, the system directories, the
# program's own folder. In musl, libc.so is the loader itself, so it is resolved to the
# file the loader was installed as.
#
# The dynamic section mixes two kinds of values: the section pointers (STRTAB, the
# relocations) are VMAs, while the name entries (NEEDED, RPATH, RUNPATH) are indexes
# into the string table. The VMAs are turned into file offsets through the segments;
# the indexes are used straight.
LDD = r"""#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct {
    unsigned int type, flags;
    unsigned long long offset, vaddr, paddr, filesz, memsz, align;
} Phdr;

typedef struct {
    unsigned long long tag, val;
} Dyn;

static int fd;
static char *strtab;
static char progdir[256];
static char dirs[48][512];
static int ndirs;

static void read_at(unsigned long long at, void *to, size_t len) {
    if (pread(fd, to, len, (off_t)at) != (ssize_t)len) {
        fprintf(stderr, "ldd: truncated ELF\n");
        exit(2);
    }
}

static unsigned long long rd64(unsigned long long at) {
    unsigned long long v;
    read_at(at, &v, 8);
    return v;
}

static unsigned short rd16(unsigned long long at) {
    unsigned short v;
    read_at(at, &v, 2);
    return v;
}

static const char *str_at(unsigned long long idx) {
    return strtab + idx;
}

// The kernel has no access(2); prove existence the way the loader does, with an open.
static int exists(const char *path) {
    int f = open(path, O_RDONLY);
    if (f < 0)
        return 1;
    close(f);
    return 0;
}

// The LOAD segments, so any VMA the dynamic section names can be turned into a file
// offset (the strings table may sit in a different segment than the dynamic section
// itself, as the zig-built executables show).
static Phdr segs[32];
static int nsegs;

static unsigned long long v2f(unsigned long long vma) {
    int i;
    for (i = 0; i < nsegs; i++)
        if (segs[i].vaddr <= vma && vma < segs[i].vaddr + segs[i].filesz)
            return segs[i].offset + (vma - segs[i].vaddr);
    return 0;
}

// Add one search directory, expanding $ORIGIN to the program's own folder.
static void add_one(const char *s, size_t n) {
    char buf[512];
    size_t o = 0, i;
    if (!n)
        return;
    for (i = 0; i < n; i++) {
        if (!memcmp(s + i, "$ORIGIN", 7)) {
            size_t len = strlen(progdir);
            if (o + len >= sizeof buf - 8)
                break;
            memcpy(buf + o, progdir, len);
            o += len;
            i += 6;
        } else {
            if (o + 1 >= sizeof buf - 8)
                break;
            buf[o++] = s[i];
        }
    }
    buf[o] = 0;
    if (!o)
        return;
    for (i = 0; i < (size_t)ndirs; i++)
        if (!strcmp(dirs[i], buf))
            return;
    if (ndirs < 48)
        strcpy(dirs[ndirs++], buf);
}

static void add_paths(const char *spec) {
    const char *p;
    if (!spec || !*spec)
        return;
    for (p = spec; ; ) {
        const char *start = p;
        size_t n = 0;
        while (*p && *p != ':') {
            p++;
            n++;
        }
        add_one(start, n);
        if (!*p)
            break;
        p++;
    }
}

int main(int argc, char **argv) {
    unsigned char ident[16];
    unsigned int type, phentsize, phnum, i, j;
    unsigned long long phoff, dynoff = 0, strtaboff = 0, strsz = 0;
    unsigned long long needed[64], nd = 0, rpathidx = 0, runpathidx = 0, base = 0x7f0000000000;
    const char *slash;
    Dyn d;

    if (argc != 2) {
        fprintf(stderr, "usage: ldd <program>\n");
        return 2;
    }
    fd = open(argv[1], O_RDONLY);
    if (fd < 0) {
        perror("ldd");
        return 2;
    }
    if (pread(fd, ident, 16, 0) != 16 || memcmp(ident, "\x7f" "ELF", 4) || ident[4] != 2 || ident[5] != 1) {
        fprintf(stderr, "ldd: %s: not a 64-bit little-endian ELF file\n", argv[1]);
        return 2;
    }
    type = rd16(16);
    if (type != 2 && type != 3) {
        fprintf(stderr, "ldd: %s: not an executable\n", argv[1]);
        return 2;
    }
    phoff = rd64(32);
    phentsize = rd16(54);
    phnum = rd16(56);
    printf("%s:\n", argv[1]);
    for (i = 0; i < phnum && nsegs < 32; i++) {
        Phdr p;
        read_at(phoff + (unsigned long long)i * phentsize, &p, 56);
        if (p.type == 1)
            segs[nsegs++] = p;
        if (p.type == 2)
            dynoff = p.offset;
    }
    if (!dynoff) {
        printf("\tno shared libraries\n");
        return 0;
    }
    // The entries of the dynamic section are VMAs; each is turned into a file offset
    // through the segment that contains it, which works for fixed and for
    // position-independent programs alike.
    for (j = 0; ; j++) {
        if (j >= 256)
            break;
        read_at(dynoff + (unsigned long long)j * 16, &d, 16);
        if (d.tag == 5)
            strtaboff = v2f(d.val);
        else if (d.tag == 10)
            strsz = d.val;
        if (!d.tag)
            break;
    }
    for (j = 0; j < 256; j++) {
        read_at(dynoff + (unsigned long long)j * 16, &d, 16);
        if (!d.tag)
            break;
        if (d.tag == 1 && nd < 64)
            needed[nd++] = d.val;
        else if (d.tag == 28)
            rpathidx = d.val;
        else if (d.tag == 29)
            runpathidx = d.val;
    }
    strtab = malloc(strsz ? strsz : 1);
    if (!strtab)
        exit(2);
    if (strtaboff)
        read_at(strtaboff, strtab, strsz ? strsz : 1);
    else
        strtab[0] = 0;
    slash = strrchr(argv[1], '/');
    if (slash)
        snprintf(progdir, sizeof progdir, "%.*s", (int)(slash - argv[1]), argv[1]);
    else
        strcpy(progdir, ".");
    if (!nd) {
        printf("\tno shared libraries\n");
        return 0;
    }
    // The loader's search order.
    add_paths(rpathidx ? str_at(rpathidx) : 0);
    add_paths(getenv("LD_LIBRARY_PATH"));
    add_paths(runpathidx ? str_at(runpathidx) : 0);
    add_paths("/lib:/usr/lib:/lib64");
    add_paths(progdir);
    for (i = 0; i < nd; i++) {
        const char *name = str_at(needed[i]);
        char path[576];
        if (!strcmp(name, "libc.so")) {
            // In musl the loader is its own libc.
            if (!exists("/lib/ld-musl-x86_64.so.1"))
                printf("\tlibc.so => /lib/ld-musl-x86_64.so.1 (0x%llx)\n", base + i * 0x10000);
            else
                printf("\tlibc.so => not found\n");
            continue;
        }
        for (j = 0; j < (int)ndirs; j++) {
            snprintf(path, sizeof path, "%s/%s", dirs[j], name);
            if (getenv("LDD_DEBUG"))
                fprintf(stderr, "ldd: trying %s (exists %d)\n", path, exists(path));
            if (!exists(path)) {
                printf("\t%s => %s (0x%llx)\n", name, path, base + i * 0x10000);
                break;
            }
        }
        if (j == (int)ndirs)
            printf("\t%s => not found\n", name);
    }
    return 0;
}
"""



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

# The wyse kernel gates every library mapping: a .so maps only from the system
# directories or the program's own folder, and it says so in its own words.
X86_REFUSED = "refused, libraries load only from /lib, /usr/lib and the program's own folder"

X86_CHECKS = [
    # The file the kernel opens for a dynamic program is itself a loader: run it and it
    # announces itself the way musl's ldso does.
    ("/lib/ld-musl-x86_64.so.1", ["musl libc (x86_64)", "Dynamic Program Loader"], 1),
    # The dynamic program runs, the static one runs beside it, and the same source's
    # dynamic build resolves its libraries through /lib/ld-musl-x86_64.so.1.
    ("dyn-hello", ["dynhello foo 42 from /usr/lib"], 0),
    ("dyn-static", ["dynhello foo 42 from a static build"], 0),
    # ldd: the same command, the same output shape as the aarch64 card's.
    ("ldd /usr/bin/dyn-hello", ["libfoo.so => /usr/lib/libfoo.so (0x", "libc.so => /lib/ld-musl-x86_64.so.1 (0x"], 0),
    ("ldd /usr/bin/dyn-static", ["no shared libraries"], 0),
    # dlopen/dlsym of a plugin through the dynamic linker.
    ("dyn-plugin /usr/lib/dynlink/plugin.so", ["plugin answer 142, missing symbol not found", "dlclose 0"], 0),
    # The C++ dynamic path: mangled symbols, the C++ runtime inside libc.
    ("dyn-cpp", ["cpp hello: wyse 42"], 0),
    # A program NEEDED-ing a library the stick does not carry: a clear refusal, exit 127.
    # musl's ldso wordings, not glibc's "error while loading shared libraries"
    ("dyn-missing", ["Error loading shared library libmissing.so", "No such file or directory"], 127),
    # $ORIGIN: the program's own folder is searched before the system directories.
    ("mkdir -p /root/dl && cp /usr/bin/dyn-hello /usr/bin/dyn-origin /usr/share/dynlink/libfoo.so /root/dl/ && chmod 755 /root/dl/dyn-hello /root/dl/dyn-origin", [], 0),
    ("/root/dl/dyn-origin", ["dynhello foo 42 from its own folder"], 0),
    ("ldd /root/dl/dyn-origin", ["libfoo.so => /root/dl/libfoo.so (0x"], 0),
    # LD_LIBRARY_PATH works for a normal program...
    ("LD_LIBRARY_PATH=/root/dl /root/dl/dyn-hello", ["dynhello foo 42 from its own folder"], 0),
    # ...but a setuid program ignores it, and a library outside the trusted directories
    # is refused: the same sandboxing as the aarch64 card. On this board the home
    # directory's mode bits do not stick (a read-only layering quirk), so the setuid
    # dance happens in /tmp/dl instead.
    ("mkdir -p /tmp/dl && cp /usr/bin/dyn-hello /usr/share/dynlink/libfoo.so /tmp/dl/ && chmod 755 /tmp/dl/dyn-hello /tmp/dl/libfoo.so", [], 0),
    ("LD_LIBRARY_PATH=/tmp/dl /tmp/dl/dyn-hello", ["dynhello foo 42 from its own folder"], 0),
    ("chmod 4755 /tmp/dl/dyn-hello", [], 0),
    ("LD_LIBRARY_PATH=/tmp/dl /tmp/dl/dyn-hello", ["dynhello foo 42 from /usr/lib"], 0),
    ("cp /usr/lib/dynlink/plugin.so /usr/share/dynlink/libfoo.so /tmp/", [], 0),
    ("dyn-plugin /tmp/plugin.so", [f"/tmp/plugin.so: {X86_REFUSED}", "dlopen failed: Error loading shared library /tmp/plugin.so: Permission denied"], 2),
    ("LD_LIBRARY_PATH=/tmp /root/dl/dyn-hello", [f"/tmp/libfoo.so: {X86_REFUSED}", "Error loading shared library libfoo.so: Permission denied"], 127),
    # Text relocations: a .so with them is refused by dlopen, a program with them is
    # refused at exec.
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


def build_zig(target, work):
    # The x86_64 flow: zig cc is the whole toolchain, exactly as for the x86_64 userland.
    src = os.path.join(work, "src")
    os.makedirs(src)
    for name, text in (("foo.c", FOO), ("hello.c", HELLO), ("host.c", HOST), ("plugin.c", PLUGIN),
                       ("textrel.c", TEXTREL), ("cppfoo.cpp", CPPFOO), ("cpphello.cpp", CPPHELLO),
                       ("missing.c", MISSING), ("missinglib.c", MISSINGLIB), ("ldd.c", LDD)):
        with open(os.path.join(src, name), "w") as f:
            f.write(text)
    usr = os.path.join(work, "usr")
    for d in ("bin", "lib/dynlink", "share/dynlink"):
        os.makedirs(os.path.join(usr, d))

    def zc(*args, cc="cc"):
        subprocess.run(["zig", cc, "-target", target, "-O2", *args], cwd=src, check=True)

    zc("-shared", "-fPIC", '-DFOO_WHERE="/usr/lib"', "foo.c", "-o", os.path.join(usr, "lib", "libfoo.so"))
    zc("-shared", "-fPIC", '-DFOO_WHERE="its own folder"', "foo.c", "-o", os.path.join(usr, "share", "dynlink", "libfoo.so"))
    zc("-fPIE", "-pie", "-dynamic", "hello.c", "-L" + os.path.join(usr, "lib"), "-lfoo", "-o", os.path.join(usr, "bin", "dyn-hello"))
    zc("-fPIE", "-pie", "-dynamic", "hello.c", "-L" + os.path.join(usr, "lib"), "-lfoo", "-Wl,-rpath,$ORIGIN", "-o", os.path.join(usr, "bin", "dyn-origin"))
    zc("-fPIE", "-pie", "-dynamic", "host.c", "-o", os.path.join(usr, "bin", "dyn-plugin"))
    zc("-shared", "-fPIC", "plugin.c", "-o", os.path.join(usr, "lib", "dynlink", "plugin.so"))
    zc("-shared", "-fPIC", "-Wl,-z,notext", "textrel.c", "-o", os.path.join(usr, "lib", "dynlink", "libtextrel.so"))
    zc("-fPIE", "-pie", "-dynamic", "-DMAIN", "-Wl,-z,notext", "textrel.c", "-o", os.path.join(usr, "bin", "dyn-textrel"))
    zc("-static", "-fPIE", "-pie", '-DFOO_WHERE="a static build"', "hello.c", "foo.c", "-o", os.path.join(usr, "bin", "dyn-static"))
    zc("-shared", "-fPIC", "cppfoo.cpp", "-o", os.path.join(usr, "lib", "libcppfoo.so"), cc="c++")
    zc("-fPIE", "-pie", "-dynamic", "cpphello.cpp", "-L" + os.path.join(usr, "lib"), "-lcppfoo", "-o", os.path.join(usr, "bin", "dyn-cpp"), cc="c++")
    # Link against a stub; the stub is not put on the stick, so the NEEDED entry dangles.
    zc("-shared", "-fPIC", "missinglib.c", "-o", os.path.join(src, "libmissing.so"))
    zc("-fPIE", "-pie", "-dynamic", "missing.c", "-L" + src, "-lmissing", "-o", os.path.join(usr, "bin", "dyn-missing"))
    zc("-static", "-fPIE", "-pie", "ldd.c", "-o", os.path.join(usr, "bin", "ldd"))
    return usr


def run_zig(target, ldso, cpio, qemu):
    work = tempfile.mkdtemp(prefix="bramble-dynlink-x86-")
    try:
        usr = build_zig(target, work)
        subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio,
                        f"lib/ld-musl-x86_64.so.1={ldso}", f"usr=@{usr}"], check=True)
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
        for command, expect, status in X86_CHECKS:
            g.check(command, expect, status)
    finally:
        g.close()
    print("\nPASS: a program zig linked dynamically running on the stick's own /lib/ld-musl-x86_64.so.1, "
          "a static build of the same source beside it, ldd, dlopen and dlsym of a plugin, the C++ dynamic path, "
          "a NEEDED library missing from the stick refused with a clear error, $ORIGIN, LD_LIBRARY_PATH working and "
          "refused for setuid programs, and text relocations refused")


def main():
    argv = sys.argv[1:]
    if argv[:1] == ["--zig"]:
        target, ldso, cpio, qemu = argv[1], os.path.abspath(argv[2]), argv[3], argv[4:]
        run_zig(target, ldso, cpio, qemu)
        return
    tool, pack, ldso, cpio, qemu = os.path.abspath(argv[0]), os.path.abspath(argv[1]), argv[2], argv[3], argv[4:]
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
