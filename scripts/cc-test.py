#!/usr/bin/env python3
import base64
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

ASM = """.global _start
_start:
    mov x0, 1
    adr x1, msg
    mov x2, 9
    mov x8, 64
    svc 0
    mov x0, 7
    mov x8, 93
    svc 0
msg:
    .ascii "assembled"
"""

HELLO = """#include <stdio.h>
int main(int argc, char **argv) {
    printf("hello from gcc, %d args\\n", argc);
    return 3;
}
"""

LIB_A = "int twice(int x) { return 2 * x; }\n"
LIB_B = "int square(int x) { return x * x; }\n"
LIB_MAIN = """#include <stdio.h>
int twice(int);
int square(int);
int main(void) { printf("library %d\\n", twice(square(7))); return 0; }
"""

MATH = """#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(void) {
    double r = sqrt(2.0) * cos(0.0);
    char *p = malloc(1 << 20);
    memset(p, 'x', 1 << 20);
    printf("math %.6f %d\\n", r, p[12345] == 'x');
    free(p);
    return 0;
}
"""

FILES = """#include <stdio.h>
int main(void) {
    FILE *f = fopen("/root/note.txt", "w");
    if (!f) return 1;
    fputs("kept in home\\n", f);
    fclose(f);
    f = fopen("/root/note.txt", "r");
    char line[64];
    if (!f || !fgets(line, sizeof line, f)) return 2;
    printf("read back: %s", line);
    return 0;
}
"""

THREADS = """#include <pthread.h>
#include <stdio.h>
static int total;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static void *work(void *arg) {
    for (int i = 0; i < 100000; i++) {
        pthread_mutex_lock(&lock);
        total++;
        pthread_mutex_unlock(&lock);
    }
    return arg;
}
int main(void) {
    pthread_t t[4];
    for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, work, 0);
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    printf("threads %d\\n", total);
    return 0;
}
"""

CXX = """#include <algorithm>
#include <iostream>
#include <map>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>
struct Shape { virtual ~Shape() = default; virtual int area() const = 0; };
struct Box : Shape { int w, h; Box(int w, int h) : w(w), h(h) {} int area() const override { return w * h; } };
int main() {
    std::vector<std::unique_ptr<Shape>> shapes;
    for (int i = 1; i <= 4; i++) shapes.push_back(std::make_unique<Box>(i, i + 1));
    int sum = 0;
    for (auto &s : shapes) sum += s->area();
    std::map<std::string, int> words{{"b", 2}, {"a", 1}};
    std::vector<int> v{5, 3, 9, 1};
    std::sort(v.begin(), v.end());
    try {
        throw std::runtime_error("caught");
    } catch (const std::exception &e) {
        std::cout << "c++ " << sum << " " << words.begin()->first << " " << v.front() << v.back() << " " << e.what() << std::endl;
    }
    return 0;
}
"""

SPAWN = """#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
extern char **environ;
int main(void) {
    char *argv[] = {"sh", "-c", "exit 5", NULL};
    pid_t pid;
    int st = -1;
    if (posix_spawn(&pid, "/bin/sh", NULL, NULL, argv, environ) != 0 || waitpid(pid, &st, 0) != pid || !WIFEXITED(st) || WEXITSTATUS(st) != 5) return 1;
    int sys = system("exit 3");
    if (!WIFEXITED(sys) || WEXITSTATUS(sys) != 3) return 2;
    FILE *p = popen("echo through sh", "r");
    char line[64] = {0};
    if (!p || !fgets(line, sizeof line, p) || pclose(p) != 0 || strcmp(line, "through sh\\n") != 0) return 3;
    printf("spawned the shell\\n");
    return 0;
}
"""

BAD = "int main(void) { return undefined_name; }\n"


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def put(g, path, text):
    data = text.encode()
    g.check(f"rm -f {path}", [], 0)
    for i in range(0, len(data), 240):
        chunk = base64.b64encode(data[i : i + 240]).decode()
        g.check(f"echo {chunk} | base64 -d >> {path}", [], 0)


def timed(g, command, expect, status, seconds=600):
    start = time.time()
    g.check(command, expect, status, seconds)
    return time.time() - start


def main():
    tree, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    mkcpio = os.path.join(here, "mkcpio.py")
    ldso = os.path.join(tree, os.pardir, "lib", "ld-musl-aarch64.so.1")
    linker = [f"lib/ld-musl-aarch64.so.1={ldso}"] if os.path.exists(ldso) else []
    subprocess.run([sys.executable, "-I", mkcpio, cpio, f"usr=@{tree}", *linker], check=True)
    g = at.Guest(qemu)
    results = []
    try:
        if not g.wait(rb"bramble login: ", 180, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 30, 0):
            fail("root could not log in over serial")
        put(g, "/root/hello.s", ASM)
        g.check("as /root/hello.s -o /root/hello.o", [], 0)
        g.check("ld -static -pie --no-dynamic-linker /root/hello.o -o /root/asm", [], 0)
        g.check("/root/asm", ["assembled"], 7)
        g.check("objdump -d /root/hello.o", ["svc", "_start"], 0)
        g.check("readelf -h /root/asm", ["DYN", "AArch64"], 0)
        results.append("as, ld, objdump and readelf")
        if not os.path.exists(os.path.join(tree, "bin", "gcc")):
            print("\nPASS (binutils only): " + ", ".join(results))
            return
        g.check("gcc --version", ["gcc (GCC) 16.2.0"], 0)
        put(g, "/root/hello.c", HELLO)
        t = timed(g, "gcc -O2 -Wall /root/hello.c -o /root/hello", [], 0)
        g.check("/root/hello a b", ["hello from gcc, 3 args"], 3)
        g.check("cd /root && ./hello", ["hello from gcc, 1 args"], 3)
        results.append(f"C hello world ({t:.1f} s to compile and link)")
        g.check("cc -o /root/hello2 /root/hello.c && /root/hello2", ["hello from gcc"], 3)
        for name, text in (("a.c", LIB_A), ("b.c", LIB_B), ("main.c", LIB_MAIN)):
            put(g, f"/root/{name}", text)
        g.check("cd /root && gcc -c a.c b.c && ar rcs libab.a a.o b.o && gcc main.c -L. -lab -o lib && ./lib", ["library 98"], 0)
        g.check("nm /root/libab.a", ["T twice", "T square"], 0)
        results.append("a static library with ar and nm")
        if linker:
            g.check("cd /root && gcc -shared -fPIC a.c b.c -o libab.so && gcc -dynamic main.c -L. -lab -o dynlib && LD_LIBRARY_PATH=/root ./dynlib", ["library 98"], 0)
            g.check("readelf -d /root/dynlib", ["libab.so", "libc.so"], 0)
            results.append("a shared library and a program linked against it with gcc -dynamic")
        put(g, "/root/math.c", MATH)
        g.check("gcc -O2 /root/math.c -o /root/math -lm && /root/math", ["math 1.414214 1"], 0)
        put(g, "/root/files.c", FILES)
        g.check("gcc /root/files.c -o /root/files && /root/files", ["read back: kept in home"], 0)
        put(g, "/root/threads.c", THREADS)
        g.check("gcc -O2 -pthread /root/threads.c -o /root/threads && /root/threads", ["threads 400000"], 0)
        results.append("libm, malloc, files in the home folder and pthreads")
        put(g, "/root/spawn.c", SPAWN)
        g.check("gcc /root/spawn.c -o /root/spawn && /root/spawn", ["spawned the shell"], 0)
        results.append("posix_spawn, system and popen of /bin/sh from a compiled program")
        put(g, "/root/shapes.cc", CXX)
        t = timed(g, "g++ -O2 -std=c++20 /root/shapes.cc -o /root/shapes", [], 0)
        g.check("/root/shapes", ["c++ 40 a 19 caught"], 0)
        results.append(f"C++20 with the standard library and exceptions ({t:.1f} s)")
        put(g, "/root/bad.c", BAD)
        g.check("gcc /root/bad.c -o /root/bad", ["undefined_name", "error"], 1)
        g.check("ls /tmp", [], 0)
        results.append("compile errors reported with status 1")
    finally:
        g.close()
    print("\nPASS: " + ", ".join(results))


if __name__ == "__main__":
    main()
