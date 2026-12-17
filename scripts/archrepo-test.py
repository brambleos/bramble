#!/usr/bin/env python3
"""One folder, two repositories: what a server that holds both machines must serve.

The aarch64 repository sits at the root of the folder, byte for byte what a
repository has always been; the x86_64 one sits in the x86_64/ folder of it,
signed with the same key, its list lines naming the machine so a signed list
from one machine can never be served in place of the other's. This check
builds both halves of one folder with a throwaway key, checks what pkgrepo
wrote on the host, and boots a Pi (the aarch64 half) that must see and install
only its own half, and refuse a package of the other half pointed at it as a
local file.

  python3 -I scripts/archrepo-test.py PACK AARCH64_APPS X86_64_APPS <qemu and its arguments>

A tree package (`pack --kind files`) is in both halves, with a different
marker inside each machine's copy: those are the packages the ports and the
Debian trees arrive as, and the kernel reads the machine from the manifest
with its own rules.
"""
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def load(name, file):
    import importlib.util

    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")

SERIAL = 500
VERSION = "1.0"
TREE = "twoarch"  # a pack --kind files package, one copy per machine
BOTH = "hello"  # packed for each machine, so it is the interesting one
AARCH = "aarch64"
X86 = "x86_64"
AARCH_ONLY = "bench"
X86_ONLY = "abi"


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def need(cond, why):
    if not cond:
        fail(why)


def app(apps, name):
    path = os.path.join(apps, name + ".app")
    if not os.path.exists(path):
        fail(f"{path} is not built; run make archrepo-apps for the x86_64 half")
    return path


def tree_package(pack, arch):
    """A files package holding one marker that names the machine it was built for."""
    work = os.path.join(tempfile.mkdtemp(prefix="bramble-archrepo-tree-"), "root")
    os.makedirs(os.path.join(work, "usr", "share", "bramble-two-arch"))
    with open(os.path.join(work, "usr", "share", "bramble-two-arch", "machine"), "w") as f:
        f.write(arch + "\n")
    out = os.path.join(work, f"{TREE}-{arch}.app")
    done = subprocess.run([pack, "--kind", "files", work, out, "--name", TREE, "--version", VERSION, "--arch", arch], capture_output=True, text=True)
    if done.returncode != 0:
        fail(f"pack --kind files for {arch}: {done.stdout}{done.stderr}")
    return out


def publish(root, key, arch, lines, serial):
    """Build the repository of the one machine given into root (the x86_64 one goes
    into the x86_64/ folder of root, which is where a server keeps it)."""
    recipes = os.path.join(root, "..", f"recipes-{arch}")
    with open(recipes, "w") as f:
        for name, path in lines:
            f.write(f"{name} {VERSION} {path} A two-machine test package called {name}\n")
    args = [sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, root, key, str(serial)]
    if arch != AARCH:
        args += ["--arch", arch]
    done = subprocess.run(args, capture_output=True, text=True)
    if done.returncode != 0:
        fail(f"pkgrepo build for {arch}: {done.stdout}{done.stderr}")
    return done.stdout


def publish_both(root, key, aarch_apps, x86_apps, serial):
    """Both halves of one served folder, signed with the one key: the aarch64
    repository at the root and the x86_64 one in the x86_64/ folder of it."""
    trees = {arch: tree_package(os.environ["PACK"], arch) for arch in (AARCH, X86)}
    aarch_lines = [(BOTH, app(aarch_apps, BOTH)), (AARCH_ONLY, app(aarch_apps, AARCH_ONLY)), (TREE, trees[AARCH])]
    x86_lines = [(BOTH, app(x86_apps, BOTH)), (X86_ONLY, app(x86_apps, X86_ONLY)), (TREE, trees[X86])]
    publish(root, key, AARCH, aarch_lines, serial)
    publish(root, key, X86, x86_lines, serial)


def signed_lines(root, name):
    return open(os.path.join(root, name)).read().splitlines()


def check_layout(root):
    """What pkgrepo wrote, read on the host: each half is the layout of a single
    machine, in its own lines, under its own name, in its own folder."""
    aarch_index = signed_lines(root, "index")
    need(aarch_index[0] == repo.FORMAT, f"the aarch64 list changed its format line: {aarch_index[0]!r}")
    x86_index = signed_lines(os.path.join(root, "x86_64"), "index")
    need(x86_index[0] == repo.X86_FORMAT, f"the x86_64 list does not name its machine: {x86_index[0]!r}")
    for arch, index, only in ((AARCH, aarch_index, AARCH_ONLY), (X86, x86_index, X86_ONLY)):
        rows = [l[len("package "):].split("\t") for l in index if l.startswith("package ")]
        names = [r[0] for r in rows]
        need(len(rows) == 3, f"the {arch} index holds {len(rows)} package lines, not three: {names}")
        for r in rows:
            need(r[4] == f"pool/{r[0]}-{VERSION}.app", f"{r[0]}: the pool name carries the machine: {r[4]!r}")
        need(BOTH in names and only in names and TREE in names, f"the {arch} index is missing its own packages: {names}")
        meta = signed_lines(os.path.join(root, "x86_64"), "meta") if arch == X86 else signed_lines(root, "meta")
        want = repo.X86_META_FORMAT if arch == X86 else repo.META_FORMAT
        need(meta[0] == want, f"the {arch} details do not name their machine: {meta[0]!r}")
    # The two copies of the shared name are different programs.
    a = os.path.getsize(os.path.join(root, "pool", f"{BOTH}-{VERSION}.app"))
    x = os.path.getsize(os.path.join(root, "x86_64", "pool", f"{BOTH}-{VERSION}.app"))
    need(a != x, "the two copies of the shared package are the same file")
    # A package packed for the other machine is refused at build time.
    recipes = os.path.join(root, "..", "recipes-cross")
    with open(recipes, "w") as f:
        f.write(f"{BOTH} {VERSION} {app(os.environ['X86APPS'], BOTH)} cross-arch test\n")
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, os.path.join(root, "..", "cross"), os.environ["KEY"]], capture_output=True, text=True)
    need(done.returncode != 0, "pkgrepo did not refuse a package packed for the other machine")
    need(f"for {X86}" in done.stdout + done.stderr, f"the refusal did not name the machine: {done.stdout}{done.stderr}")


def main():
    pack, aarch_apps, x86_apps = (os.path.abspath(a) for a in sys.argv[1:4])
    qemu = sys.argv[4:]
    work = tempfile.mkdtemp(prefix="bramble-archrepo-")
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    os.environ["PACK"] = pack
    os.environ["X86APPS"] = x86_apps
    os.environ["KEY"] = key
    publish_both(root, key, aarch_apps, x86_apps, SERIAL)
    check_layout(root)
    print("ok: one folder holds both repositories, each in its own lines and its own folder")

    httpd = net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    g = net.Guest(qemu)
    try:
        g.login()
        g.run(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not save the repository")
        g.run("pkg update", f"3 packages (serial {SERIAL})", "pkg update did not read the aarch64 repository at the root of the folder", 60)
        out = g.run("pkg list; echo repo-arch-listed", "repo-arch-listed", "pkg list did not finish", 40)
        for name in (BOTH, AARCH_ONLY, TREE):
            need(f"{name} {VERSION}" in out, f"pkg list hid {name}, a package this machine can install")
        need(X86_ONLY not in out, f"pkg list showed {X86_ONLY}, which is in the other machine's folder")
        g.run(f"pkg search {X86_ONLY}; echo repo-arch-status=$?", "No packages match", f"pkg search found {X86_ONLY}, a package for the other machine", 40)
        g.run(f"pkg info {BOTH}", "Arch: aarch64", f"pkg info did not name the machine {BOTH} was packed for", 40)
        # The other machine's program, pulled by hand out of its folder: it is
        # refused when it is pointed at by hand, and the refusal names both.
        g.run(f"curl -o /tmp/other.app {url}x86_64/pool/{X86_ONLY}-{VERSION}.app && echo repo-curl-ok", "repo-curl-ok", "curl could not fetch the other machine's package", 60)
        g.run("pkg install /tmp/other.app", f"{X86_ONLY} is for x86_64 machines; this one is aarch64", "pkg install did not refuse the other machine's package", 60)
        g.run(f"pkg install {BOTH}", f"Installed {BOTH} {VERSION}.", f"pkg install could not fetch {BOTH} from the aarch64 pool", 120)
        g.run(f"pkg install {AARCH_ONLY}", f"Installed {AARCH_ONLY} {VERSION}.", f"pkg install of {AARCH_ONLY} failed", 120)
        g.run(f"pkg install {TREE}", f"Installed {TREE} {VERSION}.", "pkg install refused the tree package that names its machine", 120)
        g.run("pkg verify; echo repo-arch-status=$?", "repo-arch-status=0", "pkg verify failed: the aarch64 bytes did not arrive", 60)
        found = g.run("cat /usr/share/bramble-two-arch/machine; echo repo-arch-tree-$?", "repo-arch-tree-0", "the marker inside the tree package did not come back", 40)
        need(AARCH in found and X86 not in found, f"the tree package that arrived was not the {AARCH} one: {found}")
        g.finish()
    finally:
        g.close()
        httpd.shutdown()
    print("\nPASS: the folder held both repositories; the Pi saw, installed and verified only "
          "its own, and a package of the other machine, pointed at by hand, was refused naming both")
    return 0


if __name__ == "__main__":
    sys.exit(main())
