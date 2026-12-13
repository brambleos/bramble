import re

import abi_data as D
BASE = D.ZIG_INCLUDE + "/"
def fields(arch, file, struct):
    txt = open(BASE + arch + file).read()
    m = re.search(r"struct\s+%s\s*\{(.*?)\};" % struct, txt, re.S)
    if not m:
        return "NOT FOUND"
    out = []
    for line in m.group(1).splitlines():
        line = line.strip().rstrip(",")
        if line and not line.startswith(("//", "/*")):
            out.append(line)
    return " | ".join(out)

def define(arch, file, name):
    txt = open(BASE + arch + file).read()
    m = re.search(r"^#\s*define\s+%s\s+(\S+)" % name, txt, re.M)
    return m.group(1) if m else "?"

for arch in ("x86_64-linux-musl/", "aarch64-linux-musl/"):
    a = arch.split("-")[0]
    print(f"== {a}")
    print("  dirent64:", fields(arch, "bits/dirent.h", "dirent64"))
    print("  stat:", fields(arch, "bits/stat.h", "stat"))
    print("  statfs:", fields(arch, "bits/statfs.h", "statfs"))
    print("  sigset:", fields(arch, "bits/signal.h", "sigset"), "NSIG=", define(arch, "bits/signal.h", "__NSIG"))
    print("  tms:", fields(arch, "bits/types.h", "tms") or fields(arch, "bits/time.h", "tms"))
    print("  itimerval:", fields(arch, "bits/types.h", "itimerval"))
    print("  sigaction:", fields(arch, "bits/signal.h", "sigaction"))
