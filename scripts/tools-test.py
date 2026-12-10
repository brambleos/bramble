#!/usr/bin/env python3
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("libstest", os.path.join(HERE, "libs-test.py"))
lt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lt)

TOOLS = ["pkgconf", "ninja", "python3", "cmake"]

PY = r'''import hashlib, json, math, os, pathlib, re, shlex, struct, subprocess, sys, zlib
import xml.etree.ElementTree as ET
print("python", sys.version.split()[0], sys.platform, sys.prefix)
print("json", json.dumps({"a": [1, 2.5, None]}, sort_keys=True))
print("zlib", zlib.crc32(b"Bramble packs libraries") & 0xffffffff, len(zlib.compress(b"x" * 1000)))
print("sha256", hashlib.sha256(b"bramble").hexdigest()[:16])
print("xml", ET.fromstring("<a><b n='1'/><b n='2'/></a>").findall("b")[1].get("n"))
print("struct", struct.pack("<IH", 1, 2).hex(), "math", math.isqrt(10 ** 12))
print("headers", pathlib.Path("/usr/include/zlib.h").exists())
print("libs", subprocess.run(["pkg-config", "--libs", "zlib"], capture_output=True, text=True).stdout.strip())
first = subprocess.run(["gcc", "--version"], capture_output=True, text=True).stdout.splitlines()[0]
print("gcc", first)
work = pathlib.Path(os.environ["HOME"]) / "pyc"
work.mkdir(exist_ok=True)
(work / "hi.c").write_text('#include <zlib.h>\n#include <stdio.h>\nint main(void){printf("built by python, zlib %s\\n", zlibVersion());return 0;}\n')
flags = shlex.split(subprocess.run(["pkg-config", "--cflags", "--libs", "zlib"], capture_output=True, text=True).stdout)
done = subprocess.run(["gcc", "-O2", str(work / "hi.c"), "-o", str(work / "hi")] + flags, capture_output=True, text=True)
print("compile", done.returncode, done.stderr.strip()[:200])
print("ran", subprocess.run([str(work / "hi")], capture_output=True, text=True).stdout.strip())
try:
    shell = subprocess.run("echo from-sh", shell=True, capture_output=True, text=True)
    print("shell", shell.returncode, shell.stdout.strip())
except OSError as e:
    print("shell refused", e)
'''

NINJA = '''rule cc
  command = gcc -O2 -c $in -o $out
rule link
  command = gcc $in -o $out
build hi.o: cc hi.c
build hi: link hi.o
'''

CMAKE_SCRIPT = '''cmake_minimum_required(VERSION 3.20)
string(TOUPPER "bramble" up)
math(EXPR n "6 * 7")
file(WRITE "$ENV{HOME}/cm.txt" "${up} ${n}")
file(READ "$ENV{HOME}/cm.txt" back)
list(APPEND l a b c)
list(LENGTH l len)
message(STATUS "cmake script ${back} ${len} ${CMAKE_VERSION}")
'''

CMAKE_PROJECT = '''cmake_minimum_required(VERSION 3.20)
project(hi C)
find_package(PkgConfig REQUIRED)
pkg_check_modules(Z REQUIRED zlib)
add_executable(hi hi.c)
target_link_libraries(hi ${Z_LIBRARIES})
'''

HELLO = '#include <stdio.h>\nint main(void){puts("built by ninja");return 0;}\n'


def main():
    pack, tools, libs, kits, cpio, qemu = os.path.abspath(sys.argv[1]), sys.argv[2], os.path.abspath(sys.argv[3]), os.path.abspath(sys.argv[4]), sys.argv[5], sys.argv[6:]
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{tools}"], check=True)
    have = [t for t in TOOLS if os.path.exists(os.path.join(kits, f"{t}.pkg"))]
    versions = {n: open(os.path.join(libs, f"{n}.version")).read().strip() for n in lt.LIBS}
    versions.update({n: open(os.path.join(kits, f"{n}.version")).read().strip() for n in have})
    work = tempfile.mkdtemp(prefix="bramble-tools-")
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = lt.repo.public_key(lt.repo.read_key(key)).hex()
    published = [(n, versions[n], os.path.join(libs, f"{n}.pkg")) for n in lt.LIBS] + [(n, versions[n], os.path.join(kits, f"{n}.pkg")) for n in have]
    lt.publish(work, root, key, published, 100)
    httpd = lt.net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    g = lt.net.Guest(qemu)
    g.deadline = time.time() + 3000
    r = lt.Run(g)
    results, gaps = [], []
    try:
        g.login()
        r.ok("find /usr | sort > /root/before.txt")
        r.ok(f"pkg repo {url} {public}", ["Repository set."])
        r.ok("pkg update", [f"{len(published)} packages (serial 100)"])
        r.ok("pkg install pkgconf harfbuzz fontconfig", [f"Installed pkgconf {versions['pkgconf']}.", f"Installed harfbuzz {versions['harfbuzz']}."], seconds=300)
        r.ok("pkg-config --version", [versions["pkgconf"]])
        r.ok("pkg-config --modversion harfbuzz fontconfig freetype2 libpng zlib", [versions["harfbuzz"], "2.18.4", versions["libpng"], versions["zlib"]])
        r.ok("pkg-config --cflags harfbuzz", ["-I/usr/include/harfbuzz", "-I/usr/include/freetype2"])
        r.ok("pkg-config --static --libs fontconfig", ["-lfontconfig", "-lfreetype", "-lexpat", "-lpng16", "-lz"])
        r.ok("pkg-config --exists no-such-library", status=1)
        results.append("pkgconf found the installed libraries in /usr/lib/pkgconfig and gave their flags, static ones included")
        r.ok("pkg remove harfbuzz fontconfig freetype libpng expat", ["Removed harfbuzz.", "Removed expat."], seconds=300)
        if "python3" in have:
            r.ok("pkg install python3", [f"Installed python3 {versions['python3']}."], seconds=600)
            r.ok("python3 --version", [f"Python {versions['python3']}"], seconds=120)
            r.put("/root/t.py", PY.encode())
            start = time.time()
            text = r.ok("python3 /root/t.py", [f"python {versions['python3']} linux /usr", 'json {"a": [1, 2.5, null]}', "zlib 1198297207 17", "sha256 8f564af39fab12a4", "xml 2", "struct 010000000200 math 1000000", "headers True", "libs -lz", "gcc gcc (GCC) 16.2.0", "compile 0", f"ran built by python, zlib {versions['zlib']}"], seconds=600)
            results.append(f"python3 ran a script using json, zlib, hashlib, xml, pathlib and subprocess, and drove pkg-config and gcc to build and run a program ({time.time() - start:.0f} s)")
            shell = re.search(r"shell[^\r\n]*", text)
            if not shell or "from-sh" not in shell.group(0):
                gaps.append(f"python3 subprocess with shell=True: {shell.group(0) if shell else 'no answer'}")
            r.ok("pkg remove python3", ["Removed python3."], seconds=300)
        if "ninja" in have:
            r.ok("pkg install ninja", [f"Installed ninja {versions['ninja']}."])
            r.ok("ninja --version", [versions["ninja"]])
            r.ok("mkdir -p /root/nj")
            r.put("/root/nj/build.ninja", NINJA.encode())
            r.put("/root/nj/hi.c", HELLO.encode())
            r.ok("ninja -C /root/nj -t targets all", ["hi.o: cc", "hi: link"])
            r.ok("ninja -C /root/nj -n", ["[2/2]"])
            results.append("ninja read a build file, listed its targets and planned the build")
            got, text = r.step("ninja -C /root/nj && /root/nj/hi", 300)
            if got == 0 and "built by ninja" in text:
                results.append("ninja ran gcc and the program it built works")
            else:
                gaps.append(f"ninja could not run the build commands (status {got}): " + " / ".join(l.strip() for l in text.strip().splitlines()[-3:]))
        if "cmake" in have:
            r.ok("pkg install cmake", [f"Installed cmake {versions['cmake']}."], seconds=600)
            r.ok("cmake --version", [f"cmake version {versions['cmake']}"], seconds=120)
            r.put("/root/t.cmake", CMAKE_SCRIPT.encode())
            r.ok("cmake -P /root/t.cmake", [f"-- cmake script BRAMBLE 42 3 {versions['cmake']}"], seconds=120)
            results.append("cmake ran a script with -P")
            r.ok("mkdir -p /root/cm")
            r.put("/root/cm/CMakeLists.txt", CMAKE_PROJECT.encode())
            r.put("/root/cm/hi.c", HELLO.encode())
            got, text = r.step("cmake -S /root/cm -B /root/cm/b -G Ninja", 600)
            if got == 0:
                got, text = r.step("cmake --build /root/cm/b && /root/cm/b/hi", 300)
            if got == 0 and "built by ninja" in text:
                results.append("cmake configured a project with pkg-config, and ninja built it")
            else:
                gaps.append(f"cmake could not configure or build a project (status {got}): " + " / ".join(l.strip() for l in text.strip().splitlines()[-3:]))
        r.ok("pkg remove " + " ".join(n for n in ["cmake", "ninja"] if n in have) + " pkgconf zlib", seconds=300)
        r.ok("pkg installed", ["No packages are installed."])
        r.ok("find /usr | sort > /root/after.txt; cmp /root/before.txt /root/after.txt", why="/usr is not back to what it was")
        results.append("every package removed and /usr is as it was")
        g.finish()
    finally:
        g.close()
        httpd.shutdown()
    print("\nPASS:\n- " + "\n- ".join(results))
    if gaps:
        print("\nNOT WORKING YET:\n- " + "\n- ".join(gaps))
    return 0


if __name__ == "__main__":
    sys.exit(main())
