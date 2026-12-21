#!/usr/bin/env python3
# Install from the built-in repository and use what came back, so a publication that only worked on
# the machine that made it is caught here rather than on someone's desktop. The package tests use a
# throwaway repository they sign themselves; this one trusts the key built into the kernel, which is
# the only way to check that what the repository host serves is what a Bramble will actually accept.
#
#   python3 -I scripts/repo-check.py <qemu and its arguments, as the Makefile passes them>
import importlib.util
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")

# name: (version, what to run to prove it works). The order matters: the round-trip uses zip before
# it uses anything that reads what zip wrote.
ARCHIVES = [
    ("zip", "3.0", "cd /root; rm -rf repo-check; mkdir repo-check; cd repo-check; echo bramble > hello.txt; zip -q test.zip hello.txt"),
    ("unzip", "6.0", "cd /root/repo-check; unzip -t test.zip > /dev/null"),
    ("tar", "1.35", "cd /root/repo-check; tar cf a.tar hello.txt; tar tf a.tar | grep -q hello.txt"),
    ("gzip", "1.15", "cd /root/repo-check; cp hello.txt g.txt; gzip -f g.txt; gzip -t g.txt.gz; gzip -d g.txt.gz; grep -q bramble g.txt"),
    ("bsdtar", "3.8.11", "cd /root/repo-check; bsdtar tf test.zip | grep -q hello.txt"),
    ("bsdcpio", "3.8.11", "cd /root/repo-check; echo bramble | bsdcpio -o -H newc -F c.cpio 2>/dev/null; bsdcpio -i -F c.cpio; echo bsdcpio-ok"),
    ("bsdunzip", "3.8.11", "cd /root/repo-check; bsdunzip -t test.zip > /dev/null"),
]


def main(qemu):
    g = net.Guest(qemu)
    try:
        check(g)
    finally:
        g.close()


def check(g):
    g.login()
    # The built-in repository is what the kernel was configured with; no `pkg repo` here on purpose.
    g.run("pkg update", "packages (serial", "pkg update did not fetch the built-in repository", 60)
    g.run("pkg search bsdtar", "bsdtar 3.8.11", "pkg search did not find the published bsdtar", 40)
    g.run("pkg info bsdtar", "libarchive", "pkg info did not describe the published bsdtar", 40)
    for name, version, _ in ARCHIVES:
        g.run(f"pkg install {name}", f"Installed {name} {version}.", f"pkg install {name} failed", 180)
    for name, _, command in ARCHIVES:
        g.run(command + "; echo repo-check-exit-$?", "repo-check-exit-0", f"{name} did not work after installing from the repository", 60)
    g.run("pkg verify; echo repo-check-exit-$?", "repo-check-exit-0", "pkg verify failed on installs from the repository", 60)
    print("\nPASS: the built-in repository served the archive ports and they work: "
          + ", ".join(n for n, _, _ in ARCHIVES))
    g.finish()


if __name__ == "__main__":
    main(sys.argv[1:])
