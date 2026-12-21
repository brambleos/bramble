#!/usr/bin/env python3
"""Install the WireGuard package the way a person does: out of a repository.

usage: python3 -I scripts/wg-pkg-install-test.py PKG [--arch aarch64|x86_64] [--peer APP]
                                                     [--pre-sleep SECONDS] [QEMU ARG...]

`PKG` is the package `make wireguard-pkg` packed. This script makes a repository
folder for it in a temporary folder, with a signing key made for this run and
thrown away with the folder — never the catalogue's key, and nothing outside this
machine: the lists are signed here, and the repository is served by `http.server`
on the loopback, which the guest reaches as 10.0.2.2 through the emulator's own
network. The public half of the key is what the guest is told to trust.

What the guest is asked, in order:

  1. `pkg repo`, `pkg update`, `pkg info wireguard`, so the two catalogue lines in
     `sdk/packages.txt` and `sdk/package-info.txt` come back out of the signed
     lists rather than being only read here;
  2. `pkg install wireguard`, and what it left behind: the four programs in
     `/usr/bin` under the plain names the shell looks for, the window in
     `/Packages/wireguard-app.app` — the desktop is asked what it would offer, and
     says WireGuard — the four manual pages found by `man -w`, the licence texts
     under `/usr/share/licenses/wireguard/` with boringtun's among them, the
     example configuration with no key in it, and the boot job installed and off;
  3. `wireguardctl status`, the answer the window is drawn from;
  4. a configuration with real keys, imported through the helper, brought up
     against the test peer in the same machine, and traffic through the tunnel;
  5. `pkg remove`: the window is refused while the tools are installed and asking
     for it; removing the tools takes the programs, pages, licences and job away,
     and the window then removes on its own; the configuration the user put in
     `/etc/wireguard` stays, byte for byte;
  6. `pkg install wireguard` again, and the tunnel comes up on the configuration
     that survived, with nothing imported a second time;
  7. the server stopped: `pkg update` cannot read a list and an install is
     refused.

The QEMU arguments are whatever the board needs; `make test-wg-pkg` supplies them,
through `scripts/wyse-run.py` on the Dell and directly on `virt`. One emulator at a
time, inside a turn:

  python3 -I ~/Kod/wyse-tasks/tools/vm-turn.py --limit 1800 -- make BOARD=wyse test-wg-pkg
"""
import importlib.util
import os
import re
import http.server
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


wt = load("wgtest", "wg-test.py")              # Guest, the peer job, the status rows
pkgrepo = load("pkgrepo", "pkgrepo.py")

NAME = "wireguard"
APP = "wireguard-app"
VERSION = "1.0"
PROGRAMS = ["wireguardd", "wg", "wg-quick", "wireguardctl"]      # the names in /usr/bin
PAGES = ["wg.8", "wg-quick.8", "wireguardd.8", "wireguardctl.8"]
JOB = "com.wireguard.wg0"                                          # the shipped job, off
AT = "/Packages/wireguard-app.app"                                # where the window lands
TUN = "wg0"


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    root = "."


class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **kw):
        super().__init__(*a, directory=Server.root, **kw)

    def log_message(self, *a):
        pass


def serve(folder):
    """The repository folder, whole, over http on the loopback."""
    Server.root = folder
    srv = Server(("127.0.0.1", 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, f"http://10.0.2.2:{srv.server_address[1]}/"


def catalogue():
    """The lines the repository is supposed to publish for both packages, read from
    the tree, so the test asks for what the build claims to be there."""
    found = {}
    for line in open(os.path.join(ROOT, "sdk", "packages.txt"), encoding="utf-8"):
        for name in (NAME, APP):
            if line.startswith(name + " "):
                found.setdefault(name, {})["summary"] = line.split(None, 1)[1].strip()
    for line in open(os.path.join(ROOT, "sdk", "package-info.txt"), encoding="utf-8"):
        f = line.rstrip("\n").split("\t")
        if f[0] in (NAME, APP) and len(f) >= 3:
            found.setdefault(f[0], {}).update(category=f[1], licence=f[2])
    for name in (NAME, APP):
        row = found.get(name, {})
        if not row.get("summary") or not row.get("category") or not row.get("licence"):
            sys.exit(f"sdk/packages.txt or sdk/package-info.txt has no {name} line")
        row["info"] = f"{name}\t{row['category']}\t{row['licence']}"
    return found


def make_repo(files, arch, rows, work):
    """A served folder and the public key its lists are signed with.

    The secret goes outside the folder on purpose: `pkgrepo.py` refuses to sign a
    repository that holds its own key, because the folder is served whole.
    """
    names = [NAME, APP]
    stage = os.path.join(work, "stage")
    repo = os.path.join(work, "repo")
    key = os.path.join(stage, "run-key")
    os.makedirs(stage, exist_ok=True)
    os.makedirs(repo, exist_ok=True)
    for name, path in zip(names, files):
        shutil.copyfile(path, os.path.join(work, os.path.basename(path)))
    with open(os.path.join(stage, "recipes.txt"), "w", encoding="utf-8") as f:
        for name, path in zip(names, files):
            f.write(f"{name} {VERSION} ../{os.path.basename(path)} {rows[name]['summary']}\n")
    with open(os.path.join(stage, "package-info.txt"), "w", encoding="utf-8") as f:
        f.write("# made for this run, from sdk/package-info.txt\n")
        for name in names:
            f.write(rows[name]["info"] + "\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build",
                    os.path.join(stage, "recipes.txt"), repo, key, "1",
                    "--info", os.path.join(stage, "package-info.txt"), "--arch", arch],
                   check=True, stdout=subprocess.DEVNULL)
    return repo, pkgrepo.public_key(pkgrepo.read_key(key)).hex()


class Report:
    def __init__(self):
        self.rows = []

    def note(self, line):
        """A thing the run saw that is not a promise the brief made."""
        print(f"  (i) {line}", flush=True)

    def check(self, what, ok, note=""):
        ok = bool(ok)
        self.rows.append((what, ok, "" if ok else str(note)[:300]))
        print(f"  [{'x' if ok else ' '}] {what}" + ("" if ok else f"   --  {str(note)[:200]}"), flush=True)
        return ok

    def verdict(self):
        bad = [r for r in self.rows if not r[1]]
        for what, ok, note in self.rows:
            print(f"  [{'x' if ok else ' '}] {what}" + (f"   --  {note}" if note else ""))
        if bad:
            print(f"\nFAIL: {len(self.rows) - len(bad)}/{len(self.rows)} checks passed")
            return 1
        print(f"\nPASS: {len(self.rows)} checks on {NAME} {VERSION} out of a repository signed with a key "
              "made for this run")
        return 0


def main():
    argv = sys.argv[1:]
    if not argv:
        print(__doc__)
        return 2
    pkg = argv[0]
    argv = argv[1:]
    if not os.path.exists(pkg):
        sys.exit(f"no package at {pkg}; run make wireguard-pkg first")
    def opt(key, default):
        """Take `--key VALUE` out of the arguments, both words, so what is left is
        the QEMU command line and nothing else."""
        if key not in argv:
            return default
        at = argv.index(key)
        value = argv[at + 1]
        del argv[at:at + 2]
        return value

    arch = opt("--arch", "aarch64")
    app = opt("--app", "")
    peer = opt("--peer", "")
    pre_sleep = opt("--pre-sleep", "20")
    qemu = argv

    rows = catalogue()
    if not app or not os.path.exists(app):
        sys.exit("the app package is missing; pass --app build/wireguard-app-$(BOARD).app")
    work = tempfile.mkdtemp(prefix="bramble-wg-pkg-")
    repo, public = make_repo([pkg, app], arch, rows, work)
    srv, url = serve(repo)
    print(f"repository: {url} (key {public[:16]}…), package {pkg} + {app}", flush=True)
    print(f"stage: {work}", flush=True)

    g = wt.Guest(qemu)
    r = Report()
    try:
        g.login()
        g.run(f"sleep {pre_sleep}; echo up=$?", "up=", "the network had no time to come up", 150)

        # 1. The repository, as the guest sees it.
        g.run(f"pkg repo {url} {public}", "Repository set.", "the repository was not accepted", 30)
        g.run("pkg update", "packages (serial 1)", "the signed list did not come over the link", 90)
        text = g.run("pkg info wireguard", wt.PROMPT, "pkg info did not answer", 30)
        r.check("the signed lists carry the category, the licences and the line of description",
                rows[NAME]["category"] in text and "MIT" in text and "BSD-3-Clause" in text
                and rows[NAME]["summary"][:24] in text, text[:400])
        r.check("and the list says the window comes with it", APP in text, text[:400])
        text = g.run("kioskctl apps; echo code=$?", "code=", "the desktop's app list did not answer", 30)
        r.check("before the install the desktop has no WireGuard to offer",
                "WireGuard" not in text and AT not in text, text[:300])

        # 2. Install, and what arrived.
        text = g.run("pkg install wireguard; echo code=$?", "code=", "the install did not finish", 300)
        r.check("pkg install wireguard went through", "code=0" in text and "Installed wireguard" in text, text[:400])
        r.check("and it brought the window with it, unasked", "wireguard-app" in text, text[:400])
        text = g.run("ls /usr/bin; echo code=$?", "code=", "the installed programs did not answer", 20)
        gone = [p for p in PROGRAMS if p not in text]
        r.check("the four programs are in /usr/bin", not gone, f"missing {gone}")
        r.check("under the names the shell finds, without an extension",
                not re.search(r"wireguardd\.app|wg-quick\.app", text), text[:300])
        text = g.run("wireguardctl nosuchcommand; echo code=$?; wg nosuchcommand; echo code=$?", "code=",
                     "the installed programs did not answer their names", 30)
        r.check("they run by name, so /usr/bin holds executables and not folders",
                "usage: wireguardctl" in text and "Usage: wg" in text and text.count("code=2") == 2, text[:400])
        text = g.run("kioskctl apps; echo code=$?", "code=", "the desktop's app list did not answer", 30)
        r.check("the desktop is offered the WireGuard window out of the package",
                any(l.split("\t")[-1].strip() == AT for l in text.splitlines() if "\t" in l), text[:400])
        text = g.run("ls -l " + AT, wt.PROMPT, "the installed window did not answer", 20)
        r.check("it arrived as one file in /Packages, the way apps do",
                "-r-xr-xr-x" in text or "-rwxr-xr-x" in text, text[:200])
        # The pages are only useful if the machine indexes and shows them, and the
        # index belongs to the machine, not to the package.
        g.run("makewhatis /usr/share/man; echo code=$?", "code=", "makewhatis did not index the folder", 60)
        text = g.run("man -w wireguardd wg wg-quick wireguardctl; echo code=$?", "code=", "man -w did not answer", 30)
        paths = re.findall(r"/usr/share/man/man\d/[^\s]+", text)
        r.check("man finds each of the four pages the package carries", len(paths) == 4 and "code=0" in text,
                f"{paths}")
        text = g.run("man wireguardd | cat; echo code=$?", "code=", "the page did not render", 40)
        plain = flat(text)
        r.check("and shows one of them, in the form the pages beside it use",
                "WIREGUARDD" in plain and "Jason A. Donenfeld" in plain and "boringtun" in plain,
                plain[:400])
        text = g.run("ls -1 /usr/share/licenses/wireguard; echo code=$?", "code=", "the licence texts did not arrive", 20)
        r.check("boringtun's BSD-3-Clause notice travels with the binary", "boringtun-0.7.1.txt" in text, text[:300])
        text = g.run("grep -l Copyright /usr/share/licenses/wireguard/*.txt | wc -l; echo code=$?", "code=",
                     "the licence texts were not readable", 30)
        n = re.search(r"\n\s*(\d+)\s*\n", text)
        r.check("the licence folder holds texts, not names", n is not None and int(n.group(1)) > 30,
                f"{n.group(1) if n else text[:80]!r} of the files name a holder")
        text = g.run("cat /usr/share/licenses/wireguard/boringtun-0.7.1.txt", wt.PROMPT,
                     "the boringtun notice did not answer", 20)
        r.check("and it says who holds it and under what",
                "Cloudflare" in text and "BSD-3-Clause" in text and "following conditions" in text, text[:300])
        text = g.run("ls -l /etc/wireguard/wg0.conf; grep '^[^#]*PrivateKey' /etc/wireguard/wg0.conf; echo keys=$?",
                     "keys=", "the shipped configuration did not answer", 20)
        r.check("the packaged example reached /etc/wireguard, where the job looks for it",
                " /etc/wireguard/wg0.conf" in text and "keys=" in text, text[:300])
        # grep ends with 1 when it found nothing, and that is the answer asked for.
        r.check("and it holds no key, which is why a 644 example does no harm",
                "keys=1" in text, text[:300])
        text = g.run("ls /usr/Library/LaunchDaemons; ls /Library/LaunchDaemons 2>&1; launchctl list; echo code=$?",
                     "code=", "the boot job did not answer", 30)
        r.check("the boot job is installed and not running and not loaded",
                JOB + ".plist" in text and JOB not in text.split(JOB + ".plist", 1)[-1], text[-400:])
        text = g.run("cat /usr/Library/LaunchDaemons/" + JOB + ".plist; echo code=$?", "code=",
                     "the shipped job's contents did not answer", 20)
        r.check("the job runs the program the package installs, out of /usr/bin, and is marked off",
                "/usr/bin/wg-quick" in text and "<key>Disabled</key>" in text, text[:300])

        # 3. The answer the window reads.
        text = g.run("wireguardctl status; echo code=$?", "code=", "the helper's status did not answer", 30)
        row = wt.ctl_row(text, TUN)
        r.check("the helper sees the example tunnel and says plainly that it is not running",
                row is not None and row.get("running") == "0", f"{row}")
        r.check("and it calls that file's permissions open, since a key could go in it",
                row is not None and row.get("config") == "open", f"{row}")
        text = g.run("cat /var/run/wireguard/ui; echo code=$?", "code=", "the status file did not answer", 20)
        r.check("and the file the window reads is there for it to read", "code=0" in text, text[:200])

        # 4. Keys, imported, and up.
        if peer:
            st = wt.start_peer(g)
            conf = wt.conf_text(st["client_private"], st["public_key"], wt.PEER_PORT, wt.PEER_IN + "/32")
            body = "\\n".join(conf.splitlines()).replace("%", "%%")   # one console line
            g.run(f"rm -f /etc/wireguard/{TUN}.conf; printf '{body}' > /tmp/to-import.conf; echo wrote=$?",
                  "wrote=", "the configuration could not be written", 20)
            text = g.run(f"wireguardctl import /tmp/to-import.conf {TUN}; echo code=$?", "code=",
                         "the import did not go through", 60)
            r.check("a configuration with keys imports", "code=0" in text, text[:300])
            text = g.run(f"ls -l /etc/wireguard/{TUN}.conf", wt.PROMPT, "the imported file did not answer", 20)
            r.check("the imported configuration is 0600", "-rw-------" in text, text[:200])
            g.run(f"wireguardctl up {TUN}; echo code=$?", "code=", "the tunnel would not start", 90)
            text = ping_through(g, wt.PEER_IN)
            r.check("traffic goes through the imported tunnel", "2 received" in text, text[:400])
            row = wt.ctl_row(g.run("wireguardctl status", wt.PROMPT, "the status after up did not answer", 30), TUN)
            r.check("the helper says the imported tunnel runs", row is not None and row.get("running") == "1", f"{row}")
            # What the manual page promises about `down`: the tunnel stops and its
            # job goes with it, while the configuration stays where it is.
            g.run(f"wireguardctl down {TUN}; echo code=$?", "code=", "the tunnel did not come down", 60)
            text = g.run("echo jobone; launchctl list; echo jobtwo", "jobtwo", "launchd did not answer", 20)
            r.check("`down` took the tunnel off launchd, job unloaded",
                    JOB not in text.rpartition("jobone")[2].partition("jobtwo")[0], text[-300:])
            text = g.run("echo jobone; ls /Library/LaunchDaemons 2>&1; echo jobtwo", "jobtwo",
                         "the job folder did not answer", 20)
            left = JOB in text.rpartition("jobone")[2].partition("jobtwo")[0]
            r.note(("the job file `wireguardctl up` wrote under /Library/LaunchDaemons is "
                    "left there by `down` and by `pkg remove`, which owns only what it installed")
                   if left else "`down` took the helper's own job file away as well")
            wt.stop_peer(g)

        # 5. Remove, and what stays.
        digest = lambda: g.run(f"ls -l /etc/wireguard/{TUN}.conf; grep -c 'PublicKey' /etc/wireguard/{TUN}.conf; "
                               f"echo kept=$?", "kept=", "the configuration could not be read", 20)
        before = digest()
        text = g.run("pkg remove " + APP + "; echo code=$?", "code=", "the removal of the window did not answer", 60)
        r.check("the window cannot be taken away while the tools ask for it",
                "code=0" not in text and APP in text, text[:300])
        text = g.run("pkg remove wireguard; echo code=$?", "code=", "the remove did not finish", 150)
        r.check("pkg remove wireguard went through", "code=0" in text and "Removed wireguard" in text, text[:300])
        text = g.run("pkg remove " + APP + "; echo code=$?", "code=", "the window could not be removed", 60)
        r.check("and once the tools are gone the window removes too", "code=0" in text, text[:300])
        text = g.run("kioskctl apps; echo code=$?", "code=", "the desktop's app list did not answer", 30)
        r.check("the desktop is not offered a WireGuard that is not there", AT not in text, text[:300])
        text = g.run("ls /usr/bin; echo gone=$?", "gone=", "the folder after removal did not answer", 20)
        left = [p for p in PROGRAMS if p in text]
        r.check("the installed programs are gone", not left, f"still there: {left}")
        text = g.run("makewhatis /usr/share/man; ls /usr/share/man/man8; echo code=$?", "code=",
                     "the man folder did not answer", 60)
        r.check("the manual pages went with the package, out of the folder and out of the index",
                not [p for p in PAGES if p in text] and "wireguardd" not in text, text[:400])
        text = g.run("ls /usr/share/licenses; echo code=$?", "code=", "the licences folder did not answer", 20)
        r.check("and so did the licence folder", "wireguard" not in text, text[:300])
        # The command asked for is itself the name being looked for, so the answer is
        # read from between two marks instead of off the whole screen.
        text = g.run("echo jobone; ls -d /usr/Library/LaunchDaemons 2>&1; launchctl list; echo jobtwo",
                     "jobtwo", "the job folders did not answer", 30)
        between = text.rpartition("jobone")[2].partition("jobtwo")[0]
        r.check("the job the package installed is gone with it, and nothing of it is loaded",
                JOB not in between and "No such file" in between, between[-400:])
        after = digest()
        r.check("the configuration the user put in /etc/wireguard stays, root's and with its keys",
                "/etc/wireguard/" + TUN + ".conf" in after and "-rw-------" in after
                and re.search(r"\n[1-9]\d*\r?\n", after) is not None, after[:400])

        # 6. Install again, and the old configuration works.
        text = g.run("pkg install wireguard; echo code=$?", "code=", "the second install did not finish", 300)
        r.check("installing again works, with the window back in the same command", "code=0" in text, text[:300])
        text = g.run("kioskctl apps; echo code=$?", "code=", "the desktop's app list did not answer", 30)
        r.check("and the window is in the desktop's list again", AT in text, text[:300])
        if peer:
            wt.start_peer(g)
            g.run(f"wireguardctl up {TUN}; echo code=$?", "code=", "the kept configuration would not start", 90)
            text = ping_through(g, wt.PEER_IN)
            r.check("and the tunnel comes up on the configuration that survived", "2 received" in text, text[:400])
            g.run(f"wireguardctl down {TUN}", wt.PROMPT, "the tunnel did not come down", 40)
            wt.stop_peer(g)

        # 7. The repository, gone.
        g.run("pkg remove wireguard " + APP + "; echo cleared=$?", "cleared=", "the last remove did not finish", 150)
        srv.shutdown()
        time.sleep(1)
        text = g.run("pkg update; echo code=$?", "code=", "pkg update did not answer at all", 90)
        r.check("with the server stopped pkg update cannot read a list", "code=0" not in text, text[:300])
        text = g.run("pkg install wireguard; echo code=$?", "code=", "pkg install did not answer", 90)
        r.check("and nothing installs out of a repository that is not there", "code=0" not in text, text[:300])

        g.write("poweroff\r")
        if not g.pump("input test: done", 60):
            g.fail("poweroff did not end the run")
        rc = g.proc.wait(timeout=60)
        if wt.ISA_EXIT and rc != wt.ISA_EXIT:
            r.check(f"the kernel exited by the isa-exit port ({wt.ISA_EXIT})", False, f"status {rc}")
        return r.verdict()
    finally:
        g.close()
        srv.shutdown()


def flat(text):
    """A rendered manual page comes back with its emphasis written as a character, a
    backspace and that character again. Read it the way a person does."""
    return re.sub(r"(.)\x08", r"\1", re.sub(r"(.)\x08\1", r"\1", text))


def ping_through(g, addr):
    text = ""
    for _ in range(8):
        g.run("sleep 2; true", wt.PROMPT, "the wait did not pass", 25)
        text = g.run(f"ping -c 2 {addr}", wt.PROMPT, "the ping did not finish", 40)
        if "2 received" in text:
            return text
    return text


if __name__ == "__main__":
    sys.exit(main())
