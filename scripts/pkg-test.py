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
        g.finish()
    finally:
        g.close()
        httpd.shutdown()
    print("\nPASS: pkg repo, update, search, install, run, verify, refused a changed index, an older index, another key and a damaged download, upgrade, refused a changed or unknown app in /Packages, reinstall, remove")
    return 0


if __name__ == "__main__":
    sys.exit(main())
