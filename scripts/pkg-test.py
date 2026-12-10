#!/usr/bin/env python3
import importlib.util
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")


def publish(work, root, key, packages, serial):
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        for name, version, path in packages:
            f.write(f"{name} {version} {path} A test app called {name}\n")
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, root, key, str(serial)], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: pkgrepo build: {done.stdout}{done.stderr}")


# The archive ports are optional: a tree without zig has nothing to test here, and saying so is
# better than failing. When they are built, install them the way a desktop user would and then use
# them on each other, which is the point of shipping both an Info-ZIP and a libarchive front end.
ARCHIVES = {"zip": "3.0", "unzip": "6.0", "tar": "1.35", "gzip": "1.15", "bsdtar": "3.8.11", "bsdunzip": "3.8.11"}


def archive_round_trip(g, work, root, key, apps):
    """Install the archive ports and use them on each other.

    Both halves matter: an app that installs and runs but cannot write an archive is not a port, and
    two implementations of ZIP that cannot read each other's output are not either.

    Every check looks at the exit status rather than at a word in the output. A command line is
    echoed back at the prompt, so `tar tzf b.tar.gz` "contains" hello.txt even when tar failed, and
    an earlier version of this test that looked for exactly that passed while gzip refused to run.
    """
    missing = [n for n in ARCHIVES if not os.path.exists(os.path.join(apps, n + ".app"))]
    if missing:
        print(f"note: skipping the archive round-trip, {' and '.join(missing)}.app are not built (make archivers)")
        return

    def step(command, why, seconds=90):
        try:
            return g.run(command + "; echo bramble-exit-$?", "bramble-exit-0", why, seconds)
        except SystemExit:
            # The reason matters more than the claim, and the console buffer has it.
            print(g.out.decode(errors="replace")[-4000:])
            raise

    def soft(command, works, why, seconds=20):
        """A check whose failure is reported but does not end the run: gaps in the system call layer
        are worth recording precisely, and are not the ports' fault. The window is short on purpose --
        a Guest has a deadline for the whole run, and pumping it out leaves the serial pipe closed."""
        since = len(g.out)
        g.write(command + "; echo soft-status-$?\r")
        if g.pump("soft-status-0", seconds, since):
            print(f"ok: {works}")
            return True
        print(f"note: {why}")
        return False

    # hello-rust was removed just above, so this index is the archives alone: republishing it at the
    # version already in the pool would be refused, and pkgrepo is right to refuse it.
    publish(work, root, key, [(n, v, os.path.join(apps, n + ".app")) for n, v in ARCHIVES.items()], 400)
    g.run("pkg update", "6 packages (serial 400)", "pkg update did not fetch the archive index")
    for name, version in ARCHIVES.items():
        g.run(f"pkg install {name}", f"Installed {name} {version}.", f"pkg install {name} failed", 120)
    step("cd /root; rm -rf arch; mkdir arch; cd arch; echo bramble > hello.txt; "
         "zip -q test.zip hello.txt", "zip did not write an archive")
    step("cd /root/arch; rm -rf out; mkdir out; cd out; unzip -q ../test.zip; grep -q bramble hello.txt",
         "unzip did not extract what zip wrote")
    step("cd /root/arch; unzip -t test.zip > /dev/null", "unzip -t refused its own archive")
    step("cd /root/arch; bsdunzip -t test.zip > /dev/null", "bsdunzip refused a ZIP written by zip")
    step("cd /root/arch; bsdtar tf test.zip | grep -q hello.txt",
         "bsdtar could not read a ZIP written by Info-ZIP's zip")
    step("cd /root/arch; tar cf a.tar hello.txt; tar tf a.tar | grep -q hello.txt",
         "tar did not round-trip a plain archive")
    # Extracting is where the stored time goes back onto the file, which reaches the kernel as
    # utimensat with a null path (futimens). Access is the permission half of the same story.
    step("cd /root/arch; bsdtar cf c.tar hello.txt; rm -f hello.txt; chmod 700 c.tar; bsdtar xf c.tar; "
         "grep -q bramble hello.txt", "bsdtar could not write and extract a plain tar")
    step("cd /root/arch; cp hello.txt g.txt; gzip -f g.txt; gzip -t g.txt.gz; gzip -d g.txt.gz; "
         "grep -q bramble g.txt", "gzip did not compress, test and decompress a file")
    # libarchive has its own gzip (the zlib the ports build), so a compressed tar needs no helper.
    step("cd /root/arch; bsdtar cf c.tar.gz hello.txt; test -s c.tar.gz",
         "bsdtar could not write a .tar.gz, filter chosen from the suffix")
    step("cd /root/arch; bsdtar tf c.tar.gz | grep -q hello.txt",
         "bsdtar could not read back the .tar.gz it wrote")
    # GNU tar links no compression library: -z forks a shell, which runs gzip. Two gaps in the POSIX
    # layer, not in the port, are recorded rather than hidden: a shell inside an app cannot run a
    # program (exit 126), and a file written under /tmp by one app is not readable by another.
    soft("cd /root/arch; gzip -dc c.tar.gz > /tmp/p.tar; test -s /tmp/p.tar",
         "gzip decompressed to a redirected file under /tmp",
         "gzip could not write to a redirected file under /tmp")
    soft("cd /root/arch; tar tf /tmp/p.tar | grep -q hello.txt",
         "GNU tar read the tar that gzip had unpacked",
         "`tar tf` cannot read a file under /tmp written by another app")
    soft("cd /root/arch; tar czf b.tar.gz hello.txt; tar tzf b.tar.gz | grep -q hello.txt",
         "tar -z worked",
         "`tar -z` does not work yet: GNU tar forks /bin/sh to run gzip, and the shell starts but "
         "cannot run gzip; use `gzip -f` and `tar cf` separately, or `bsdtar cf x.tar.gz`")
    g.run("pkg verify", "bsdtar 3.8.11: ok", "pkg verify failed on the archive installs", 30)

def main():
    apps, qemu = os.path.abspath(sys.argv[1]), sys.argv[2:]
    work = tempfile.mkdtemp(prefix="bramble-pkg-")
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    other = os.path.join(work, "other.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", other], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    hello = os.path.join(apps, "hello-rust.app")
    hello2 = os.path.join(apps, "hello-c.app")
    publish(work, root, key, [("hello-rust", "1.0.0", hello)], 100)
    httpd = net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    g = net.Guest(qemu)
    try:
        g.login()
        g.run("pkg list; echo status=$?", "status=1", "pkg list without an index did not fail")
        g.run(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not save the repository")
        g.run("pkg update", "1 packages (serial 100), 0 can be upgraded.", "pkg update did not fetch the signed index")
        g.run("pkg search hello", "hello-rust 1.0.0", "pkg search did not find the package")
        g.run("pkg install hello-rust", "Installed hello-rust 1.0.0.", "pkg install failed", 40)
        g.run("pkg list", "\u2713 hello-rust 1.0.0", "pkg list did not tick the installed package")
        g.run("pkg list", "1 package, 1 installed (\u2713).", "pkg list did not count the installed package")
        g.run("hello-rust.app one", "Hello from hello-rust on Bramble", "the installed app did not run")
        g.run("pkg verify", "hello-rust 1.0.0: ok", "pkg verify did not pass a good install")
        g.run("pkg install hello-rust", "hello-rust 1.0.0 is already installed.", "a second install did not notice the package was current")

        index = os.path.join(root, "index")
        good = open(index, "rb").read()
        open(index, "wb").write(good.replace(b"A test app", b"A fake app"))
        g.run("pkg update; echo status=$?", "the index signature does not match the repository key", "a changed index was accepted")
        open(index, "wb").write(good)

        publish(work, root, key, [("hello-rust", "1.0.0", hello)], 50)
        g.run("pkg update; echo status=$?", "the repository sent an older index (serial 50 after 100)", "an older index was accepted")

        publish(work, root, other, [("hello-rust", "1.0.0", hello)], 200)
        g.run("pkg update; echo status=$?", "the index signature does not match the repository key", "an index signed by another key was accepted")

        publish(work, root, key, [("hello-rust", "1.0.1", hello2)], 300)
        pool = os.path.join(root, "pool", "hello-rust-1.0.1.app")
        data = open(pool, "rb").read()
        open(pool, "wb").write(data[:-1] + bytes([data[-1] ^ 1]))
        g.run("pkg upgrade; echo status=$?", "the download does not match the signed checksum", "a damaged download was installed", 40)
        g.run("hello-rust.app", "Hello from hello-rust on Bramble", "the old version stopped working after a refused upgrade")
        g.run("pkg list", "hello-rust 1.0.0  A test app called hello-rust (1.0.1 available)", "pkg list did not show the newer version")
        g.run("pkg list", "1 can be upgraded with pkg upgrade.", "pkg list did not count the upgrade")
        open(pool, "wb").write(data)
        g.run("pkg upgrade", "Installed hello-rust 1.0.1.", "pkg upgrade did not install the new version", 40)
        g.run("pkg installed", "hello-rust 1.0.1", "the upgrade was not recorded")
        g.run("hello-rust.app", "Hello from hello-c on Bramble", "the upgraded app did not run")

        g.run("echo x >> /Packages/hello-rust.app; hello-rust.app; echo status=$?", "has changed since it was installed", "a changed package was allowed to run")
        g.run("pkg verify; echo status=$?", "DAMAGED", "pkg verify did not notice the change")
        g.run("pkg install hello-rust", "Installed hello-rust 1.0.1.", "reinstalling a damaged package failed", 40)
        g.run("cp /Packages/hello-rust.app /Packages/sneaky.app; sneaky.app; echo status=$?", "was not installed by pkg, so it will not run", "an app copied into /Packages ran")
        g.run("pkg remove hello-rust", "Removed hello-rust.", "pkg remove failed")
        g.run("hello-rust.app; echo status=$?", "status=127", "a removed package still ran")
        g.run("pkg remove hello-rust; echo status=$?", "hello-rust is not installed", "removing a missing package did not say so")

        archive_round_trip(g, work, root, key, apps)

        g.finish()
    finally:
        g.close()
        httpd.shutdown()
    print("\nPASS: pkg repo, update, search, install, run, verify, refused a changed index, an older index, another key and a damaged download, upgrade, refused a changed or unknown app in /Packages, reinstall, remove")
    return 0


if __name__ == "__main__":
    sys.exit(main())
