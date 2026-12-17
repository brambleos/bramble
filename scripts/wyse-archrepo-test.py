#!/usr/bin/env python3
"""The x86_64 half of the two-machine check: the same folder archrepo-test
builds, read from a Wyse.

The virt test proves the aarch64 side of a folder that holds both machines'
repositories; this one boots a Wyse stick in QEMU (nic virtio, over the same
served folder) and proves the mirror: the Wyse reads the repository in the
x86_64/ folder of it, sees and installs only that one, and refuses a package
of the other machine pointed at it as a local file. The folder's two halves
are signed with the same key, so a check swaps the aarch64 index and
signature onto the x86_64/index address: a signed Pi list served in place of
the Wyse one must be refused by the line that starts it, and a run with the
correct list restored shows the machine is not wedged by the refusal. Last,
the installer that builds the Wyse image is run on the host against the same
folder: it descends into the x86_64/ folder and builds its bundle from that
half, and the same run with the aarch64 list in the folder is refused by the
line that starts it.

  python3 -I scripts/wyse-archrepo-test.py PACK AARCH64_APPS X86_64_APPS [SMP] [STICK]

The stick defaults to build/wyse/stage3-stick.img: the stick whose serial
login this test's boot test has already been written against, and whose
kernel is the one under test, so build it from this tree first with
`make BOARD=wyse test-stage3 STAGE3_ONLY=shell`. QEMU runs with no display,
is bounded by a wall clock, and is killed on the way out.
"""
import hashlib
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def fail(why, transcript):
    print(f"\nFAIL: {why}")
    if transcript:
        print("transcript tail:")
        try:
            with open(transcript) as f:
                for line in f.readlines()[-25:]:
                    print("  " + line.rstrip())
        except OSError:
            pass
    sys.exit(1)


def between(text, start, end=None):
    """The stream between one marker and the next, so an answer from an earlier command
    can never be read as the answer this command wanted."""
    i = text.find(start)
    if i < 0:
        return ""
    j = text.find(end, i + len(start)) if end else len(text)
    return text[i:j if j > i else len(text)]


def boot_and_read(stick, boot, smp, transcript, send):
    boot.run_boot(stick, 300, smp, smp, transcript, "virtio", 5.0, True, send)
    with open(transcript) as f:
        return f.read()


def main():
    pack, aarch, x86 = (os.path.abspath(a) for a in sys.argv[1:4])
    smp = int(sys.argv[4]) if len(sys.argv) > 4 else 4
    stick = os.path.abspath(sys.argv[5]) if len(sys.argv) > 5 else os.path.join(ROOT, "build/wyse/stage3-stick.img")

    archrepo = load("archrepo-test", "archrepo-test.py")
    work = tempfile.mkdtemp(prefix="bramble-wyse-archrepo-")
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key],
                   check=True, capture_output=True)
    public = archrepo.repo.public_key(archrepo.repo.read_key(key)).hex()
    os.environ["PACK"] = pack
    os.environ["X86APPS"] = x86
    os.environ["KEY"] = key
    archrepo.publish_both(root, key, aarch, x86, archrepo.SERIAL)
    archrepo.check_layout(root)  # the folder is what it is; the Wyse now has to read it

    net = load("nettest", "net-test.py")
    httpd = net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    boot = load("wyseboot", "wyse-boot-test.py")
    if not os.path.exists(stick):
        fail(f"no such stick: {stick}; build it first: make BOARD=wyse test-stage3 STAGE3_ONLY=shell", None)
    x86_index_dir = os.path.join(root, "x86_64")
    good = (os.path.join(x86_index_dir, "index"), os.path.join(x86_index_dir, "index.sig"))
    stash = (os.path.join(work, "x86-index.stash"), os.path.join(work, "x86-index.sig.stash"))
    for a, b in zip(good, stash):
        shutil.copyfile(a, b)

    try:
        # The stick boots pristine (snapshot on): the boot's own store layout is still
        # writing the card when the login prompt comes up, and when it finishes it
        # recreates the home folders. A write made before it lands is wiped, so the
        # repository line is typed only after the layout has had time to settle.
        # 1. The machine's own half of the folder.
        transcript = os.path.join(work, "wyse-own.log")
        send = (
            "sleep 60",
            f"pkg repo {url} {public}",
            "pkg update",
            "pkg list",
            f"pkg info {archrepo.BOTH}",
            f"curl -o /tmp/other.app {url}pool/{archrepo.AARCH_ONLY}-{archrepo.VERSION}.app && echo repo-curl-ok",
            "pkg install /tmp/other.app",
            f"pkg install {archrepo.BOTH}",
            f"pkg install {archrepo.TREE}",
            "cat /usr/share/bramble-two-arch/machine",
            "pkg verify",
        )
        t = boot_and_read(stick, boot, smp, transcript, send)
        if "pkg repo" not in t or "Repository set." not in t:
            fail("the Wyse never reached a root shell that answers pkg", transcript)
        if f"3 packages (serial {archrepo.SERIAL})" not in t:
            fail("pkg update did not read the x86_64 repository in its folder", transcript)
        listed = between(t, "pkg list", f"pkg info {archrepo.BOTH}")
        for name in (archrepo.BOTH, archrepo.X86_ONLY, archrepo.TREE):
            if f"{name} {archrepo.VERSION}" not in listed:
                fail(f"pkg list hid {name}, a package this machine can install", transcript)
        if archrepo.AARCH_ONLY in listed:
            fail(f"pkg list showed {archrepo.AARCH_ONLY}, which is in the other machine's folder", transcript)
        info = between(t, f"pkg info {archrepo.BOTH}", "curl")
        if "Arch: x86_64" not in info:
            fail("pkg info did not name the machine", transcript)
        refused = between(t, "pkg install /tmp/other.app", f"pkg install {archrepo.BOTH}")
        if f"{archrepo.AARCH_ONLY} is for aarch64 machines; this one is x86_64" not in refused:
            fail("pkg install did not refuse the other machine's package, or the refusal did not name both", transcript)
        if f"Installed {archrepo.BOTH} {archrepo.VERSION}." not in t:
            fail(f"pkg install could not fetch {archrepo.BOTH} from the x86_64 pool", transcript)
        if f"Installed {archrepo.TREE} {archrepo.VERSION}." not in t:
            fail("pkg install refused the tree package that names its machine", transcript)
        marker = between(t, "cat /usr/share/bramble-two-arch/machine", "pkg verify")
        if archrepo.X86 not in marker or archrepo.AARCH in marker:
            fail(f"the tree package that arrived was not the x86_64 one: {marker!r}", transcript)
        verify = between(t, "pkg verify")
        for name in (archrepo.BOTH, archrepo.TREE):
            if f"{name} {archrepo.VERSION}: ok" not in verify:
                fail(f"pkg verify did not report {name} clean", transcript)
        print("ok: the Wyse saw, installed and verified only its own half of the folder")

        # 2. The aarch64 index and signature, served at the x86_64 address: the
        # signature is good, because the same key signs both halves, so the only
        # thing that can refuse it is the line that starts it.
        for dst, src in zip(good, (os.path.join(root, "index"), os.path.join(root, "index.sig"))):
            shutil.copyfile(src, dst)
        transcript = os.path.join(work, "wyse-impersonated.log")
        send = ("sleep 60", f"pkg repo {url} {public}", "pkg update")
        t = boot_and_read(stick, boot, smp, transcript, send)
        last = between(t, "pkg update")
        if "the index is not in a format this Bramble understands" not in last:
            fail("pkg update accepted the aarch64 list served at the x86_64 address", transcript)
        print("ok: the signed Pi list, served in place of the Wyse one, was refused by its first line")

        # 3. The correct list restored: the machine is not wedged by the refusal.
        for dst, src in zip(good, stash):
            shutil.copyfile(src, dst)
        transcript = os.path.join(work, "wyse-again.log")
        send = ("sleep 60", f"pkg repo {url} {public}", "pkg update")
        t = boot_and_read(stick, boot, smp, transcript, send)
        if f"3 packages (serial {archrepo.SERIAL})" not in t:
            fail("after the refusal the Wyse could not read its own list again", transcript)
        print("ok: with its own list restored, the Wyse reads it again")

        # 4. The installer that builds the Wyse image, run on the host against the same
        # folder: it descends into the x86_64/ folder, checks that list's line and
        # signature with the same key, and pulls the packages from the x86_64 pool. The
        # same run with the aarch64 list in that folder is refused by the line that
        # starts it.
        dst = os.path.join(work, "preinstall")
        ports = os.path.join(work, "ports-usr")
        os.makedirs(ports, exist_ok=True)
        def preinstall_run():
            return subprocess.run([sys.executable, "-I", os.path.join(HERE, "preinstall.py"),
                                   dst, "none", ports, "--local", root, key, "--arch", "x86_64"],
                                  capture_output=True, text=True)
        r = preinstall_run()
        if r.returncode != 0:
            fail(f"the x86_64 preinstall run against the folder failed: {r.stdout}{r.stderr}", None)
        bundle = os.path.join(dst, "bundle")
        got = sorted(n for n in os.listdir(bundle) if n.endswith(".app"))
        want = sorted(f"{n}-{archrepo.VERSION}.app" for n in (archrepo.BOTH, archrepo.X86_ONLY, archrepo.TREE))
        if got != want:
            fail(f"the preinstall bundle holds {got}, not the x86_64 half of the folder {want}", None)
        lines = open(os.path.join(bundle, "installed")).read().splitlines()
        if len(lines) != 3:
            fail(f"the preinstall installed list has {len(lines)} lines, not three", None)
        for line in lines:
            name, version, digest = line.split("\t")
            pool = open(os.path.join(root, "x86_64", "pool", f"{name}-{version}.app"), "rb").read()
            if hashlib.sha512(pool).hexdigest() != digest:
                fail(f"the preinstall {name} does not match the x86_64 pool file, so it came from the other half", None)
        print("ok: the image installer, run on the host, built its bundle from the x86_64 half of the folder")
        for dst2, src in zip(good, (os.path.join(root, "index"), os.path.join(root, "index.sig"))):
            shutil.copyfile(src, dst2)
        r = preinstall_run()
        if r.returncode == 0:
            fail("preinstall accepted the aarch64 list served in the x86_64 folder", None)
        if "the index is not in a format this Bramble understands" not in r.stderr:
            fail("preinstall's refusal of the aarch64 list did not come from the line that starts it", None)
        print("ok: the same installer run refused the aarch64 list in the x86_64 folder by its first line")
        for dst2, src in zip(good, stash):
            shutil.copyfile(src, dst2)
    finally:
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)

    print("\nPASS: the Wyse read only the repository in its folder, refused the other machine's "
          "package by hand, refused the signed Pi list served in its place, and recovered")
    return 0


if __name__ == "__main__":
    sys.exit(main())
