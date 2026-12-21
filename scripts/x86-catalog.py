#!/usr/bin/env python3
# Build the first Intel (x86_64) package catalogue: a local, signed repository holding every
# x86_64 package the Wyse build has produced, for a Wyse to point `pkg repo` at.
#
#   make BOARD=wyse libs devports archivers nano nettools nginxpkg opensshpkg gitpkg tools servers repo-apps
#   python3 -I scripts/x86-catalog.py
#
# It scans the x86_64 build outputs (ports, libraries, net tools), writes a recipes file, signs
# them with a freshly generated local key and prints the index it produced. The catalogue is the
# x86_64 half of a repository folder: its lists sit under the x86_64/ subfolder of the output
# folder, in the x86_64 lines, so a server that also holds the aarch64 repository at the root of
# the same folder serves both machines from one address. The aarch64 packages that have no
# x86_64 build yet are listed at the end with the reason from docs/packages-x86.md, so the
# catalogue's gaps stay visible in one place.

import importlib.util
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

spec = importlib.util.spec_from_file_location("pkgrepo", os.path.join(HERE, "pkgrepo.py"))
pkgrepo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pkgrepo)
VERSION = pkgrepo.VERSION

# The stage 3 test programs live in the same apps folder as the ports; they are harnesses, not
# catalogue packages.
TEST_PROGRAMS = {
    "hello", "exitcode", "null", "kread", "kread-virt", "kexec", "kexec-virt", "udf",
    "spin", "sleeper", "fp", "badptr", "stack", "big", "bench", "sys", "abi", "mem",
    "echo-lines", "rhello", "chello", "rpanic", "rfiles", "rfiles-nohome", "cfiles",
    "cipc", "cposix", "cpty", "cread", "csock", "cvdso",
}


def summaries():
    out = {}
    path = os.path.join(ROOT, "sdk", "packages.txt")
    for line in open(path, encoding="utf-8").read().splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        name, _, summary = line.partition(" ")
        out[name] = summary
    return out


def scan(build):
    """name -> (version, file). The first copy of a name wins; a conflicting version is an error."""
    dirs = [
        os.path.join(build, "apps"),
        os.path.join(build, "libs", "pkg"),
        os.path.join(build, "ports"),
        os.path.join(build, "ports", "pkg"),
        os.path.join(build, "tools", "pkg"),
        os.path.join(build, "servers", "pkg"),
        os.path.join(build, "repo-ports"),
    ]
    found = {}
    for d in dirs:
        if not os.path.isdir(d):
            continue
        # ffmpeg and mpg123 are built twice, as a library (.pkg) and as the program the sound checks
        # use (.app); the repository publishes the library, as it does for the Pi.
        for file in sorted(os.listdir(d), key=lambda f: (f.endswith(".app"), f)):
            if not (file.endswith(".app") or file.endswith(".pkg")):
                continue
            if file.endswith(".app") and os.path.exists(os.path.join(d, file[:-4] + ".pkg")):
                continue
            name = file[: -len(".app" if file.endswith(".app") else ".pkg")]
            if name in TEST_PROGRAMS:
                continue
            vfile = os.path.join(d, name + ".version")
            version = open(vfile, encoding="utf-8").read().strip() if os.path.exists(vfile) else None
            if version is None:
                print(f"skip {name}: no {name}.version beside {file}", file=sys.stderr)
                continue
            if not VERSION.match(version):
                print(f"skip {name}: version {version!r} is not a repository version", file=sys.stderr)
                continue
            if name in found and found[name][0] != version:
                print(f"skip {name}: already listed at {found[name][0]}, ignoring {version}", file=sys.stderr)
                continue
            if name not in found:
                found[name] = (version, os.path.join(d, file))
    return found


def main():
    args = sys.argv[1:]
    build = os.path.join(ROOT, "build", "x86_64")
    out = os.path.join(build, "catalog")
    key = os.path.join(build, "catalog.key")
    if len(args) == 1:
        build = args[0]
        out = os.path.join(build, "catalog")
        key = os.path.join(build, "catalog.key")

    if not os.path.isdir(build):
        sys.exit(f"error: no x86_64 build at {build}; run make BOARD=wyse first")
    recipes = os.path.join(out, "recipes.txt")
    # The programs every card carries (make card-apps) need no package, as on the Pi; one that
    # sdk/packages.txt names is published all the same.
    sums = summaries()
    card = os.path.join(build, "card-apps")
    carried = {f[:-4] for f in os.listdir(card) if f.endswith(".app")} - set(sums) if os.path.isdir(card) else set()
    found = {n: f for n, f in scan(build).items() if n not in carried}
    if not found:
        sys.exit("error: no x86_64 packages found; build the ports first")

    # A build folder can hold a stale package packed for the other machine, and one that names
    # aarch64 cannot go into the x86_64 repository: it is listed with the gap, not published.
    # The case worth naming on its own is a package that holds x86_64 programs but carries no
    # arch key: packed before the key existed, it is read by the kernel as aarch64 and would
    # never install, so it stays out of the catalogue with the reason.
    stale = {}
    for n, (v, p) in found.items():
        data = open(p, "rb").read()
        if pkgrepo.package_arch(data) != "x86_64":
            held = pkgrepo.elf_machine(data)
            if held == "x86_64":
                print(f"not x86_64: {n} ({p}) holds x86_64 programs but does not carry the arch = x86_64 key; repack it, then it can be catalogued", file=sys.stderr)
            else:
                print(f"not x86_64: {n} ({p}) names {pkgrepo.package_arch(data)}, leaving it out of the catalogue", file=sys.stderr)
            stale[n] = p
    for n in stale:
        del found[n]

    # The last catalogue's packages stay in this one unless the build holds a newer copy: the big
    # ones (PostgreSQL, Erlang, FFmpeg) are often built in another tree and only their package is here.
    kept = os.path.join(build, "catalog.kept")
    shutil.rmtree(kept, ignore_errors=True)
    pool = os.path.join(out, "x86_64", "pool")
    for line in open(recipes, encoding="utf-8") if os.path.isfile(recipes) else []:
        field = line.split()
        if len(field) < 3 or field[0].startswith("#") or field[0] in found or field[0] in carried:
            continue
        name, version = field[:2]
        for end in (".app", ".pkg"):
            old = os.path.join(pool, f"{name}-{version}{end}")
            if os.path.exists(old) and pkgrepo.package_arch(open(old, "rb").read()) == "x86_64":
                os.makedirs(kept, exist_ok=True)
                os.rename(old, os.path.join(kept, name + end))
                found[name] = (version, os.path.join(kept, name + end))
                stale.pop(name, None)
                print(f"kept from the last catalogue: {name} {version}")
    if not found:
        sys.exit("error: no x86_64 packages found, in the build or in the last catalogue; the catalogue is left as it is")

    # The repository contents are a function of the build tree, so a rerun starts from an empty
    # pool: a rebuilt package with the same version is new contents, and the builder refuses a
    # name that is already published differently rather than quietly reusing it.
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out, exist_ok=True)
    # The recipe's file is relative to the recipes file itself (which sits in the output folder),
    # so a build folder given as a relative path works: pkgrepo resolves it against the recipes
    # file's own directory, never against where the command was run from.
    with open(recipes, "w", encoding="utf-8") as f:
        f.write("# name version file summary\n")
        for name in sorted(found):
            version, path = found[name]
            rel = os.path.relpath(path, os.path.dirname(recipes))
            f.write(f"{name} {version} {rel} {sums.get(name, 'x86_64 build of ' + name)}\n")

    if os.path.exists(key):
        os.remove(key)
    pkgrepo_script = os.path.join(HERE, "pkgrepo.py")
    subprocess.run([sys.executable, "-I", pkgrepo_script, "keygen", key], check=True)
    print(f"== {len(found)} packages, key {key}")
    subprocess.run([sys.executable, "-I", pkgrepo_script, "build", recipes, out, key, "--arch", "x86_64"], check=True)

    index = os.path.join(out, "x86_64", "index")
    lines = open(index, encoding="utf-8").read().splitlines()
    print(f"== index: {lines[0].strip()}, {sum(1 for l in lines if l.startswith('package '))} packages")
    for line in lines[1:]:
        print("   " + line)

    # What the aarch64 repository has that this catalogue does not, so the gap stays visible.
    missing = sorted({n for n in sums if n not in found} | set(stale))
    if missing:
        print(f"== not in this catalogue yet: {', '.join(missing)}")


if __name__ == "__main__":
    main()
