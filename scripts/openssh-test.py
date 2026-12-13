#!/usr/bin/env python3
import glob
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ngt = load("nginxtest", "nginx-test.py")
net, repo, fail, evidence, passed = ngt.net, ngt.repo, ngt.fail, ngt.evidence, ngt.passed

SHARE = "/usr/share/openssh-test"
APPS = ["dropbear.app", "dropbearkey.app", "dbclient.app", "sed.app", "mktemp.app"]
BLOB = 1 << 20
PACKAGES = {
    "openssh": {
        "files": [
            "usr/bin/scp", "usr/bin/sftp", "usr/bin/ssh", "usr/bin/ssh-add", "usr/bin/ssh-agent", "usr/bin/ssh-copy-id",
            "usr/bin/ssh-keygen", "usr/bin/ssh-keyscan", "usr/etc/ssh/ssh_config", "usr/lib/openssh/libcrypto.so.3",
            "usr/libexec/sftp-server", "usr/share/licenses/openssh/COMPONENTS", "usr/share/licenses/openssh/LICENCE",
            "usr/share/licenses/openssh/openssl-LICENSE.txt", "usr/share/licenses/openssh/ssh-copy-id-LICENSE",
            "usr/share/licenses/openssh/zlib-LICENSE", "usr/share/man/man1/scp.1", "usr/share/man/man1/sftp.1",
            "usr/share/man/man1/ssh-add.1", "usr/share/man/man1/ssh-agent.1", "usr/share/man/man1/ssh-copy-id.1",
            "usr/share/man/man1/ssh-keygen.1", "usr/share/man/man1/ssh-keyscan.1", "usr/share/man/man1/ssh.1",
            "usr/share/man/man5/ssh_config.5", "usr/share/man/man8/sftp-server.8",
        ],
        "licences": {
            "LICENCE": "Tatu Ylonen",
            "openssl-LICENSE.txt": "Apache License",
            "zlib-LICENSE": "Jean-loup Gailly",
            "ssh-copy-id-LICENSE": "Philip Hands",
            "COMPONENTS": "OpenSSL 3.5.10",
        },
        "line": "SSH-OpenSSH AND BSD-2-Clause AND BSD-3-Clause AND ISC AND Apache-2.0 AND Zlib",
        "gpl": False,
    },
    "rsync": {
        "files": ["usr/bin/rsync", "usr/share/licenses/rsync/COPYING", "usr/share/licenses/rsync/SOURCE",
                  "usr/share/man/man1/rsync.1", "usr/share/man/man5/rsyncd.conf.5"],
        "licences": {"COPYING": "Version 3, 29 June 2007", "SOURCE": "rsync-3.5.2.tar.gz"},
        "line": "GPL-3.0-or-later",
        "gpl": "rsync-3.5.2.tar.gz",
    },
    "autossh": {
        "files": ["usr/bin/autossh", "usr/share/licenses/autossh/LICENSE", "usr/share/licenses/autossh/SOURCE",
                  "usr/share/man/man1/autossh.1"],
        "licences": {"LICENSE": "Carson Harding", "SOURCE": "autossh-1.4g.tgz"},
        "line": "BSD-style (autossh)",
        "gpl": False,
    },
    "sshpass": {
        "files": ["usr/bin/sshpass", "usr/share/licenses/sshpass/COPYING", "usr/share/licenses/sshpass/SOURCE",
                  "usr/share/man/man1/sshpass.1"],
        "licences": {"COPYING": "Version 2, June 1991", "SOURCE": "sshpass-1.10.tar.gz"},
        "line": "GPL-2.0-or-later",
        "gpl": "sshpass-1.10.tar.gz",
    },
}


def check_packages(pkgs, work):
    info = open(os.path.join(HERE, "..", "sdk", "package-info.txt")).read()
    recipes = open(os.path.join(HERE, "..", "sdk", "packages.txt")).read()
    versions, sizes = {}, {}
    for name, p in PACKAGES.items():
        pkg = os.path.join(pkgs, f"{name}.pkg")
        if not os.path.isfile(pkg):
            fail(f"no {name}.pkg in {pkgs} (make opensshpkg)")
        root = os.path.join(work, "pkgroot", name)
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgroot.py"), root, pkg], check=True, capture_output=True)
        got = sorted(os.path.relpath(os.path.join(d, f), root) for d, _, fs in os.walk(root) for f in fs)
        if got != sorted(p["files"]):
            fail(f"{name}.pkg files differ: extra {sorted(set(got) - set(p['files']))}, missing {sorted(set(p['files']) - set(got))}")
        lic = os.path.join(root, "usr", "share", "licenses", name)
        for f, text in p["licences"].items():
            if text not in open(os.path.join(lic, f), errors="replace").read():
                fail(f"{name}: {f} does not read like its licence")
        if not p["gpl"]:
            for f in os.listdir(lic):
                if "GNU General Public License" in open(os.path.join(lic, f), errors="replace").read():
                    fail(f"{name}: {f} mentions the GPL")
        elif not glob.glob(os.path.join(HERE, "..", "build", "ports", "dist", "*", p["gpl"])):
            fail(f"{name} is GPL but its source {p['gpl']} is not kept under build/ports/dist")
        if f"{name}\tNetwork\t{p['line']}\n" not in info:
            fail(f"sdk/package-info.txt has no Network line for {name} with its licences")
        if not re.search(rf"^{name} \S", recipes, re.M):
            fail(f"sdk/packages.txt has no line for {name}")
        sizes[name] = os.path.getsize(pkg)
        if sizes[name] > 64 << 20:
            fail(f"{name}.pkg is {sizes[name]} bytes, over 64 MiB")
        versions[name] = open(os.path.join(pkgs, f"{name}.version")).read().strip()
    evidence("packages hold exactly the expected files with their licences: " + ", ".join(f"{n} {versions[n]} {sizes[n]} bytes" for n in PACKAGES))
    return versions, sizes, os.path.join(work, "pkgroot")


class Host:
    def __init__(self, work, key, port):
        self.work, self.port = work, port
        self.opts = ["-F", "/dev/null", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR",
                     "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none", "-o", "BatchMode=yes", "-o", "ConnectTimeout=30", "-i", key]

    def run(self, args, seconds=120, env=None):
        try:
            return subprocess.run(args, cwd=self.work, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=seconds, env=env)
        except subprocess.TimeoutExpired:
            fail(f"{' '.join(args)} did not end in {seconds} s")

    def ssh(self, command, seconds=120):
        return self.run(["ssh", *self.opts, "-p", str(self.port), "root@127.0.0.1", command], seconds)

    def scp(self, *args):
        r = self.run(["scp", *self.opts, "-P", str(self.port), *args])
        if r.returncode != 0:
            fail(f"scp {' '.join(args)}: exit {r.returncode}: {r.stderr.strip()}")

    def sftp(self, batch):
        path = os.path.join(self.work, "batch")
        with open(path, "w") as f:
            f.write(batch)
        return self.run(["sftp", *self.opts, "-P", str(self.port), "-b", path, "root@127.0.0.1"])

    def read(self, name):
        return open(os.path.join(self.work, name), "rb").read()


def items(text):
    return [line for line in text.replace("\r", "").split("\n") if re.match(r"^[<>ch.*][fdLDS][^ ]{9} ", line)]


def main():
    pkgs, apps, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), sys.argv[3:]
    for tool in ("ssh", "scp", "sftp", "ssh-keygen"):
        if not shutil.which(tool):
            fail(f"{tool} is needed on this machine")
    for app in APPS:
        if not os.path.isfile(os.path.join(apps, app)):
            fail(f"{app} is missing from {apps}; run make dropbear toybox")
    work = tempfile.mkdtemp(prefix="bramble-openssh-")
    versions, sizes, roots = check_packages(pkgs, work)

    key = os.path.join(work, "id")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "mac-test", "-f", key], check=True)
    stage = os.path.join(work, "initrd")
    usr, appdir = os.path.join(stage, "usr"), os.path.join(stage, "apps")
    os.makedirs(os.path.join(usr, "bin"))
    os.makedirs(os.path.join(usr, SHARE.removeprefix("/usr/")))
    os.makedirs(appdir)
    shutil.copy(os.environ["OPENSSH_TEST_ZSH"], os.path.join(usr, "bin", "zsh"))
    shutil.copy(key + ".pub", os.path.join(usr, SHARE.removeprefix("/usr/"), "mac.pub"))
    askpass = os.path.join(usr, SHARE.removeprefix("/usr/"), "askpass")
    with open(askpass, "w") as f:
        f.write("#!/bin/sh\necho root\n")
    os.chmod(askpass, 0o755)
    for app in APPS:
        shutil.copy(os.path.join(apps, app), appdir)
    cpio = os.environ["OPENSSH_TEST_CPIO"]
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{usr}", f"apps={appdir}", f"system={os.environ['SYSTEM_DIR']}",
                    f"daemons={os.environ['DAEMONS_DIR']}", f"lib/ld-musl-aarch64.so.1={os.environ['OPENSSH_TEST_LDSO']}"], check=True)

    www = os.path.join(work, "www")
    os.makedirs(www)
    repo_key = os.path.join(work, "repo.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", repo_key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(repo_key)).hex()
    summaries = dict(line.split(" ", 1) for line in open(os.path.join(HERE, "..", "sdk", "packages.txt")).read().splitlines() if not line.startswith("#"))
    ngt.publish(work, www, repo_key, [(n, versions[n], os.path.join(pkgs, f"{n}.pkg"), summaries[n]) for n in PACKAGES], 100)
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"

    port = ngt.free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{port}-:22" if a.startswith("user,id=n0") else a for a in qemu]
    if not any("hostfwd" in a for a in qemu):
        qemu += ["-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{port}-:22", "-device", "usb-net,netdev=n0"]
    host = Host(work, key, port)
    blob = os.urandom(BLOB)
    with open(os.path.join(work, "blob.bin"), "wb") as f:
        f.write(blob)
    digest = hashlib.sha256(blob).hexdigest()
    results = []
    g = ngt.Guest(qemu + ["-device", f"loader,file={cpio},addr={os.environ['OPENSSH_TEST_INITRD']},force-raw=on"])
    began = time.time()
    try:
        g.login()
        g.zsh()

        g.z(f"mkdir -p /root/.ssh && chmod 700 /root/.ssh && cp {SHARE}/mac.pub /root/.ssh/authorized_keys && chmod 600 /root/.ssh/authorized_keys")
        if g.z("ls /usr/libexec/sftp-server /usr/bin/ssh 2>&1", code=None).count("No such file") != 2:
            fail("openssh is already there before pkg install")
        g.z("sshd start", "sshd started on port 22")
        r = host.ssh("echo up-$USER", 300)
        if r.returncode != 0 or "up-root" not in r.stdout:
            fail(f"the Mac's ssh could not reach Dropbear: {r.returncode} {r.stdout!r} {r.stderr!r}")
        r = host.sftp("ls /root\n")
        if r.returncode == 0:
            fail("sftp worked before sftp-server was installed")
        g.z("sshd status", "sshd is running")
        passed(results, f"Dropbear starts and serves ssh with no sftp-server installed; the Mac's sftp ends cleanly (exit {r.returncode}) and sshd keeps running")

        g.z(f"pkg repo {url} {public}", "Repository set.")
        g.z("pkg update", f"{len(PACKAGES)} packages (serial 100)")
        want = ["autossh needs openssh."] + [f"Installed {n} {versions[n]}. ({len(PACKAGES[n]['files'])} files in /usr)" for n in PACKAGES]
        g.z("pkg install autossh rsync sshpass", want, seconds=300)
        for n, p in PACKAGES.items():
            g.z(f"pkg info {n}", [f"Licence: {p['line']}", f"Version: {versions[n]}"])
        g.z("ls -l /etc/ssh && cmp /etc/ssh/ssh_config /usr/etc/ssh/ssh_config", "/etc/ssh -> /private/etc/ssh")
        g.z("ssh -V 2>&1", "OpenSSH_10.6p2, OpenSSL 3.5.10")
        passed(results, "pkg install autossh rsync sshpass pulled in openssh from the signed mirror; /etc/ssh -> /private/etc/ssh holds the vendor ssh_config; ssh -V names OpenSSL 3.5.10")

        g.z("cd /root/.ssh && ssh-keygen -q -t ed25519 -N '' -f id_ed25519 -C bramble-ed25519", seconds=60)
        g.z("ssh-keygen -q -t rsa -b 3072 -N '' -f id_rsa -C bramble-rsa", seconds=300)
        g.z("ssh-keygen -q -t ecdsa -N '' -f id_ecdsa -C bramble-ecdsa", seconds=60)
        prints = {}
        for kind, bits, label in (("ed25519", 256, "ED25519"), ("rsa", 3072, "RSA"), ("ecdsa", 256, "ECDSA")):
            text = g.z(f"ssh-keygen -lf id_{kind}.pub", f"bramble-{kind} ({label})")
            m = re.search(rf"{bits} (SHA256:[A-Za-z0-9+/]{{43}}) bramble-{kind}", text)
            if not m:
                fail(f"ssh-keygen -lf gave no {bits}-bit SHA256 fingerprint for id_{kind}.pub")
            prints[kind] = m.group(1)
        g.z("ls -l /root/.ssh", ["-rw------- 1 root root", "id_ed25519.pub", "id_rsa.pub", "id_ecdsa.pub"])
        g.z("cd /root && cat /root/.ssh/id_ed25519.pub >> /root/.ssh/authorized_keys")
        passed(results, "ssh-keygen made Ed25519, RSA 3072 and ECDSA keys in ~/.ssh (private keys 600); ssh-keygen -lf printed their fingerprints")

        g.z("ssh -n -o StrictHostKeyChecking=accept-new root@127.0.0.1 'echo hello-$USER'", ["Permanently added '127.0.0.1' (ED25519) to the list of known hosts.", "hello-root"], seconds=120)
        g.z("ssh-keygen -F 127.0.0.1", "Host 127.0.0.1 found")
        text = g.z("ssh -n -o StrictHostKeyChecking=yes -o BatchMode=yes root@127.0.0.1 uname -a", "Bramble")
        if "Permanently added" in text:
            fail("the second login added the host key again")
        g.z("printf 'Host loop\\n  HostName 127.0.0.1\\n  User root\\n' >> /etc/ssh/ssh_config")
        g.z("ssh -n -o BatchMode=yes loop 'echo config-$USER'", "config-root")
        passed(results, "ssh from Bramble to its own Dropbear with the Ed25519 key: accept-new wrote known_hosts, the next login checked it; a Host block in /etc/ssh/ssh_config was used")

        g.z("eval $(ssh-agent -s)", "Agent pid")
        g.z("echo $SSH_AUTH_SOCK", "/root/.ssh/agent/s.")
        g.z("ssh-add /root/.ssh/id_ed25519 /root/.ssh/id_rsa", ["Identity added: /root/.ssh/id_ed25519 (bramble-ed25519)", "Identity added: /root/.ssh/id_rsa (bramble-rsa)"])
        g.z("ssh-add -l", [f"256 {prints['ed25519']} bramble-ed25519 (ED25519)", f"3072 {prints['rsa']} bramble-rsa (RSA)"])
        g.z("mv /root/.ssh/id_ed25519 /root/.ssh/hidden && ssh -n -o BatchMode=yes root@127.0.0.1 'echo agent-$USER'", "agent-root")
        text = g.z("SSH_AUTH_SOCK= ssh -n -o BatchMode=yes root@127.0.0.1 'echo plain-$USER'", "Permission denied", code=255)
        if "plain-root" in text:
            fail("the login without the agent should have failed")
        g.z("mv /root/.ssh/hidden /root/.ssh/id_ed25519")
        passed(results, "ssh-agent listens on a Unix socket in ~/.ssh/agent; ssh-add loaded two keys and ssh-add -l lists them; with the key file hidden only the agent could log in")

        text = g.z("ssh-keyscan -t ed25519,rsa,ecdsa 127.0.0.1 2>/dev/null", ["127.0.0.1 ssh-ed25519 AAAA", "127.0.0.1 ssh-rsa AAAA", "127.0.0.1 ecdsa-sha2-nistp256 AAAA"])
        g.z("[ \"$(ssh-keyscan -q -t ed25519 127.0.0.1)\" = \"$(grep -v '^#' /root/.ssh/known_hosts)\" ] && echo same-$USER", "same-root")
        passed(results, "ssh-keyscan read Dropbear's Ed25519, RSA and ECDSA host keys; the Ed25519 one matches known_hosts")

        host.scp("blob.bin", "root@127.0.0.1:/root/up-scp.bin")
        g.z("sha256sum /root/up-scp.bin", digest)
        host.scp("root@127.0.0.1:/root/up-scp.bin", "down-scp.bin")
        host.scp("-O", "blob.bin", "root@127.0.0.1:/root/up-legacy.bin")
        host.scp("-O", "root@127.0.0.1:/root/up-legacy.bin", "down-legacy.bin")
        if host.read("down-scp.bin") != blob or host.read("down-legacy.bin") != blob:
            fail("a file copied back with scp differs")
        g.z("cmp /root/up-scp.bin /root/up-legacy.bin && ls -l /root/up-scp.bin", str(BLOB))
        host.scp("root@127.0.0.1:/root/.ssh/id_ed25519.pub", "bramble.pub")
        mine = subprocess.run(["ssh-keygen", "-lf", os.path.join(work, "bramble.pub")], capture_output=True, text=True).stdout
        if prints["ed25519"] not in mine:
            fail(f"the Mac's ssh-keygen gives {mine.strip()}, Bramble's gave {prints['ed25519']}")
        passed(results, f"the Mac's /usr/bin/scp copied {BLOB >> 10} KiB to Bramble and back, in SFTP mode and with -O (scp protocol); sha256 matched; the Mac's ssh-keygen agrees with Bramble's fingerprint")

        r = host.sftp("put blob.bin /root/up-sftp.bin\nget /root/up-sftp.bin down-sftp.bin\nmkdir /root/sftp-dir\nrename /root/up-sftp.bin /root/sftp-dir/moved.bin\nls -l /root/sftp-dir\n")
        if r.returncode != 0 or host.read("down-sftp.bin") != blob:
            fail(f"sftp put and get failed: {r.returncode} {r.stdout!r} {r.stderr!r}")
        listing = [line for line in r.stdout.splitlines() if "moved.bin" in line and str(BLOB) in line]
        if not listing or "1970" in listing[0] or time.strftime("%b") not in listing[0]:
            fail(f"sftp ls -l shows a wrong date: {r.stdout!r}")
        g.z("cmp /root/up-scp.bin /root/sftp-dir/moved.bin && echo sftp-$USER", "sftp-root")
        passed(results, f"the Mac's /usr/bin/sftp put, got, made a folder, renamed and listed through Dropbear and sftp-server ({listing[0].split()[-4]} {listing[0].split()[-3]} on the listing, not 1970)")

        g.z("mkdir -p /tmp/src/sub && cp /root/up-scp.bin /tmp/src/a.bin && echo hello > /tmp/src/sub/b.txt")
        g.z("rsync -a -e 'ssh -o BatchMode=yes' /tmp/src/ root@127.0.0.1:/tmp/dst/", seconds=120)
        g.z("cmp /tmp/src/a.bin /tmp/dst/a.bin && cmp /tmp/src/sub/b.txt /tmp/dst/sub/b.txt && echo rsync-$USER", "rsync-root")
        again = items(g.z("rsync -ai -e 'ssh -o BatchMode=yes' /tmp/src/ root@127.0.0.1:/tmp/dst/", seconds=120))
        if any(line[1] == "f" for line in again):
            fail(f"a second rsync copied files again: {again}")
        g.z("echo more >> /tmp/src/sub/b.txt")
        changed = items(g.z("rsync -ai -e 'ssh -o BatchMode=yes' /tmp/src/ root@127.0.0.1:/tmp/dst/", seconds=120))
        if [line.split()[-1] for line in changed if line[1] == "f"] != ["sub/b.txt"]:
            fail(f"rsync after a change sent {changed}")
        g.z("cmp /tmp/src/sub/b.txt /tmp/dst/sub/b.txt")
        passed(results, f"rsync {versions['rsync']} over ssh copied a tree; a second run sent nothing (sizes and times match), a third sent only the changed file")

        g.z(f"export SSH_ASKPASS={SHARE}/askpass SSH_ASKPASS_REQUIRE=force")
        g.z("ssh-copy-id -o PubkeyAuthentication=no -i /root/.ssh/id_ecdsa.pub root@127.0.0.1 </dev/null",
            ["1 key(s) remain to be installed", "Number of key(s) added: 1"], seconds=120)
        g.z("SSH_AUTH_SOCK= ssh -n -i /root/.ssh/id_ecdsa -o IdentitiesOnly=yes -o BatchMode=yes root@127.0.0.1 'echo ecdsa-$USER'", "ecdsa-root")
        g.z("ssh-copy-id -i /root/.ssh/id_ecdsa root@127.0.0.1 </dev/null", "All keys were skipped because they already exist", seconds=120)
        g.z("ssh-copy-id -n -i /root/.ssh/id_rsa.pub -p 22 root@127.0.0.1 </dev/null", ["Would have added the following key(s):", "bramble-rsa"], seconds=120)
        g.z("grep -c bramble-rsa /root/.ssh/authorized_keys", code=1)
        g.z("unset SSH_ASKPASS SSH_ASKPASS_REQUIRE")
        copied = "ssh-copy-id under zsh installed a key with a password (askpass, -o and -i FILE), skipped it the second time and only listed it with -n"
        if shutil.which("ssh-copy-id"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "mac-copied", "-f", os.path.join(work, "id2")], check=True)
            mac_askpass = os.path.join(work, "askpass")
            with open(mac_askpass, "w") as f:
                f.write("#!/bin/sh\necho root\n")
            os.chmod(mac_askpass, 0o700)
            home = tempfile.mkdtemp(prefix="ossh-", dir="/tmp")
            os.makedirs(os.path.join(home, ".ssh"), mode=0o700)
            env = dict(os.environ, HOME=home, SSH_ASKPASS=mac_askpass, SSH_ASKPASS_REQUIRE="force", DISPLAY="none")
            r = host.run(["ssh-copy-id", "-s", "-i", os.path.join(work, "id2.pub"), "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no",
                          "-o", "UserKnownHostsFile=/dev/null", "-o", "IdentityAgent=none", "-o", "PubkeyAuthentication=no", "root@127.0.0.1"], env=env)
            shutil.rmtree(home, ignore_errors=True)
            if r.returncode != 0:
                fail(f"the Mac's ssh-copy-id -s failed: {r.stdout!r} {r.stderr!r}")
            r = host.run(["ssh", *host.opts[:-1], os.path.join(work, "id2"), "-p", str(port), "root@127.0.0.1", "echo mac-copied-$USER"])
            if "mac-copied-root" not in r.stdout:
                fail(f"the key the Mac's ssh-copy-id -s sent does not log in: {r.stdout!r} {r.stderr!r}")
            copied += "; the Mac's ssh-copy-id -s (SFTP, password) installed a key that then logged in"
        passed(results, copied)

        g.z("autossh -V", "autossh 1.4g")
        g.z("AUTOSSH_GATETIME=0 autossh -M 0 -n -o BatchMode=yes root@127.0.0.1 'echo autossh-$USER'", "autossh-root", seconds=60)
        g.z("AUTOSSH_GATETIME=0 AUTOSSH_MAXSTART=3 AUTOSSH_LOGFILE=/tmp/as.log autossh -M 0 -n root@127.0.0.1 'echo run >> /tmp/runs; exit 1'", code=None, seconds=180)
        g.z("[ $(wc -l < /tmp/runs) -eq 3 ] && echo runs-$USER", "runs-root")
        g.z("cat /tmp/as.log", ["restarting ssh", "max start count reached"])
        passed(results, "autossh ran a command through ssh, and restarted ssh after each failure until AUTOSSH_MAXSTART=3")

        g.z("sshpass -p root ssh -n -o PubkeyAuthentication=no -o StrictHostKeyChecking=yes root@127.0.0.1 'echo sshpass-$USER'", "sshpass-root", seconds=60)
        g.z("sshpass -p wrong ssh -n -o PubkeyAuthentication=no root@127.0.0.1 'echo wrong-$USER'", code=5, seconds=90)
        passed(results, "sshpass gave ssh the password through a pty; a wrong password ends with exit 5")

        g.z("ssh-agent -k", "killed")
        g.z("ssh-add -l 2>&1", "agent", code=2)
        g.finish()
    except (Exception, SystemExit):
        if g.proc.poll() is None:
            try:
                g.z("tail -20 /var/log/system.log", code=None, seconds=20)
                g.z("ps -ef", code=None, seconds=20)
            except (Exception, SystemExit):
                pass
        raise
    finally:
        g.close()
        httpd.shutdown()
    shutil.rmtree(work, ignore_errors=True)
    print(f"\n== openssh test passed in {time.time() - began:.0f} s")
    for r in results:
        print(f"  ok: {r}")
    print("\nPASS: " + ", ".join(f"{n} {versions[n]} ({sizes[n]} bytes)" for n in PACKAGES) + " from a signed local mirror on BOARD=virt")


if __name__ == "__main__":
    main()
