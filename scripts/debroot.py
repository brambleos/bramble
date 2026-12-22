#!/usr/bin/env python3
import argparse
import hashlib
import http.client
import io
import lzma
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import time
import urllib.request

MIRROR = "https://deb.debian.org/debian"
SUITE = "trixie"
ARCH = "arm64"
# The docker platform each Debian arch runs under. arm64 runs natively on
# Apple Silicon; amd64 runs under Rosetta/QEMU emulation.
PLATFORM = {"arm64": "linux/arm64", "amd64": "linux/amd64", "armhf": "linux/arm/v7", "i386": "linux/i386", "riscv64": "linux/riscv64"}
ROOT = "usr/compat/debian"
LINKS = "usr/share/bramble-compat"
PART_MAX = 60 << 20
MERGED = ("bin", "sbin", "lib")
DROP_DIRS = ("tmp", "home", "root", "proc", "sys", "dev", "run", "mnt", "media", "srv", "boot", "var/tmp", "var/run", "var/lock", "var/log", "var/mail", "var/spool/mail")
DROP_FILES = ("etc/passwd", "etc/group", "etc/shadow", "etc/gshadow", "etc/hostname", "etc/hosts", "etc/resolv.conf", "etc/localtime", "etc/timezone", "etc/mtab", "etc/fstab", "etc/machine-id", "etc/shells")
DROP_TREES = ("usr/share/man/", "usr/share/info/", "usr/share/lintian/", "usr/share/locale/", "usr/share/bug/", "usr/share/doc-base/", "usr/share/gtk-doc/", "usr/share/help/")
KEEP_LOCALE = ("locale.alias",)
NSSWITCH = "passwd: files\ngroup: files\nshadow: files\ngshadow: files\nhosts: files dns\nnetworks: files\nprotocols: files\nservices: files\nethers: files\nrpc: files\nnetgroup: files\n"


def log(text):
    print(f"debroot: {text}", flush=True)


def get(url):
    for attempt in range(8):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "debroot"})
            with urllib.request.urlopen(req, timeout=120) as r:
                return r.read()
        except (OSError, http.client.HTTPException) as e:
            if attempt == 7:
                raise SystemExit(f"debroot: {url}: {e}")
            time.sleep(2 + attempt * 4)


def cached(cache, rel, url, sha256=None, size=None):
    path = os.path.join(cache, rel)
    if os.path.exists(path):
        data = open(path, "rb").read()
        if sha256 is None or hashlib.sha256(data).hexdigest() == sha256:
            return data
    data = get(url)
    if size is not None and len(data) != size:
        raise SystemExit(f"debroot: {url}: {len(data)} bytes, the index says {size}")
    if sha256 is not None and hashlib.sha256(data).hexdigest() != sha256:
        raise SystemExit(f"debroot: {url}: SHA-256 does not match the index")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".part"
    with open(tmp, "wb") as f:
        f.write(data)
    os.replace(tmp, path)
    return data


def stanzas(text):
    out, cur, key = [], {}, None
    for line in text.splitlines():
        if not line.strip():
            if cur:
                out.append(cur)
            cur, key = {}, None
        elif line[0] in " \t":
            if key:
                cur[key] += "\n" + line
        else:
            key, _, value = line.partition(":")
            cur[key] = value.strip()
    if cur:
        out.append(cur)
    return out


def release(args):
    text = cached(args.cache, f"dists/{args.suite}/InRelease", f"{args.mirror}/dists/{args.suite}/InRelease").decode()
    if args.keyring:
        tmp = os.path.join(args.cache, f"dists/{args.suite}/InRelease")
        r = subprocess.run(["gpgv", "--keyring", args.keyring, tmp], capture_output=True)
        if r.returncode:
            raise SystemExit(f"debroot: InRelease signature does not verify:\n{r.stderr.decode()}")
        log("InRelease signature verified")
    body = text.split("-----BEGIN PGP SIGNATURE-----")[0]
    info = stanzas(body.split("\n\n", 1)[1] if body.startswith("-----BEGIN PGP SIGNED") else body)[0]
    sums = {}
    for line in info.get("SHA256", "").splitlines():
        f = line.split()
        if len(f) == 3:
            sums[f[2]] = (f[0], int(f[1]))
    return info, sums, hashlib.sha256(text.encode()).hexdigest()


def index(args):
    info, sums, digest = release(args)
    rel = f"main/binary-{ARCH}/Packages.xz"
    sha, size = sums[rel]
    data = cached(args.cache, f"dists/{args.suite}/{rel}", f"{args.mirror}/dists/{args.suite}/{rel}", sha, size)
    packages = {}
    provides = {}
    for s in stanzas(lzma.decompress(data).decode()):
        name = s["Package"]
        if name in packages and newer(packages[name]["Version"], s["Version"]) >= 0:
            continue
        packages[name] = s
    for name, s in packages.items():
        for alt in deps(s.get("Provides", "")):
            for p, _ in alt:
                provides.setdefault(p, []).append(name)
    return info, digest, packages, provides


def sources(args):
    info, sums, digest = release(args)
    rel = "main/source/Sources.xz"
    sha, size = sums[rel]
    data = cached(args.cache, f"dists/{args.suite}/{rel}", f"{args.mirror}/dists/{args.suite}/{rel}", sha, size)
    index = {}
    for s in stanzas(lzma.decompress(data).decode()):
        index[(s["Package"], s["Version"])] = s
    wanted = set()
    for tree in args.trees:
        for line in open(os.path.join(tree, "usr/share/doc/bramble-compat/sources.txt")):
            if line.strip() and not line.startswith("#"):
                wanted.add(tuple(line.split()[:2]))
    total, missing = 0, []
    for name, version in sorted(wanted):
        s = index.get((name, version))
        if s is None:
            missing.append(f"{name} {version}")
            continue
        for line in s.get("Checksums-Sha256", "").strip().splitlines():
            sha, size, file = line.split()
            data = cached(args.out, f"{name}_{version}/{file}", f"{args.mirror}/{s['Directory']}/{file}", sha, int(size))
            total += len(data)
    log(f"{len(wanted) - len(missing)} source packages, {total >> 20} MiB, in {args.out}")
    if missing:
        raise SystemExit(f"debroot: not in {args.suite}'s source index: {', '.join(missing)}")


def order(c):
    if c == "~":
        return -1
    if c.isalpha():
        return ord(c)
    return ord(c) + 256 if c else 0


def part(a, b):
    while a or b:
        na = re.match(r"^[^0-9]*", a).group()
        nb = re.match(r"^[^0-9]*", b).group()
        for i in range(max(len(na), len(nb))):
            x, y = order(na[i] if i < len(na) else ""), order(nb[i] if i < len(nb) else "")
            if x != y:
                return -1 if x < y else 1
        a, b = a[len(na):], b[len(nb):]
        da = re.match(r"^[0-9]*", a).group()
        db = re.match(r"^[0-9]*", b).group()
        if int(da or 0) != int(db or 0):
            return -1 if int(da or 0) < int(db or 0) else 1
        a, b = a[len(da):], b[len(db):]
    return 0


def newer(a, b):
    def split(v):
        epoch, _, rest = v.rpartition(":") if ":" in v else ("0", "", v)
        up, _, rev = rest.rpartition("-") if "-" in rest else (rest, "", "0")
        return int(epoch or 0), up, rev
    ea, ua, ra = split(a)
    eb, ub, rb = split(b)
    if ea != eb:
        return -1 if ea < eb else 1
    return part(ua, ub) or part(ra, rb)


def deps(field):
    out = []
    for group in field.split(","):
        group = group.strip()
        if not group:
            continue
        alts = []
        for alt in group.split("|"):
            alt = re.sub(r"<[^>]*>", "", alt).strip()
            m = re.match(r"^([a-z0-9][a-z0-9+.-]*)(?::[a-z0-9]+)?\s*(?:\(([^)]*)\))?", alt)
            if m:
                alts.append((m[1], m[2]))
        if alts:
            out.append(alts)
    return out


def resolve(packages, provides, wanted, skip):
    chosen = {}
    todo = list(wanted)
    while todo:
        name = todo.pop()
        if name in chosen or name in skip:
            continue
        if name not in packages:
            raise SystemExit(f"debroot: no package {name}")
        s = packages[name]
        chosen[name] = s
        for group in deps(s.get("Pre-Depends", "")) + deps(s.get("Depends", "")):
            names = [n for n, _ in group]
            if any(n in chosen or n in skip for n in names):
                continue
            pick = next((n for n in names if n in packages), None)
            if pick is None:
                virtual = [p for n in names for p in provides.get(n, [])]
                rank = {"required": 0, "important": 1, "standard": 2}
                virtual.sort(key=lambda p: (rank.get(packages[p].get("Priority"), 3), int(packages[p].get("Installed-Size", 0))))
                pick = next((p for p in virtual if p in chosen), None) or (virtual[0] if virtual else None)
            if pick is None:
                raise SystemExit(f"debroot: {name} needs {' | '.join(names)}, which is not in the archive")
            todo.append(pick)
    return chosen


def members(deb):
    if not deb.startswith(b"!<arch>\n"):
        raise SystemExit("debroot: not a .deb")
    at, out = 8, {}
    while at + 60 <= len(deb):
        head = deb[at:at + 60]
        name = head[:16].decode().strip().rstrip("/")
        size = int(head[48:58].decode().strip())
        out[name] = deb[at + 60:at + 60 + size]
        at += 60 + size + (size & 1)
    return out


def open_tar(name, data):
    if name.endswith(".zst"):
        from compression import zstd
        data = zstd.decompress(data)
        return tarfile.open(fileobj=io.BytesIO(data), mode="r:")
    if name.endswith(".xz"):
        return tarfile.open(fileobj=io.BytesIO(lzma.decompress(data)), mode="r:")
    return tarfile.open(fileobj=io.BytesIO(data), mode="r:*")


def canonical(path):
    while path.startswith("./") or path.startswith("/"):
        path = path[1:] if path.startswith("/") else path[2:]
    head = path.split("/", 1)
    if head[0] in MERGED:
        path = "usr/" + path
    return path.rstrip("/")


def dropped(path):
    if path in DROP_FILES:
        return True
    if any(path == d or path.startswith(d + "/") for d in DROP_DIRS):
        return True
    if path.startswith("usr/share/doc/"):
        rest = path[len("usr/share/doc/"):]
        return "/" in rest and not rest.endswith("/copyright")
    if path.startswith("usr/share/locale/") and path[len("usr/share/locale/"):] in KEEP_LOCALE:
        return False
    return any(path.startswith(t) for t in DROP_TREES)


def unpack(tree, name, deb):
    parts = members(deb)
    data_name = next(k for k in parts if k.startswith("data.tar"))
    control_name = next(k for k in parts if k.startswith("control.tar"))
    listed, kept = [], []
    with open_tar(data_name, parts[data_name]) as t:
        for m in t.getmembers():
            path = canonical(m.name)
            if not path or ".." in path.split("/"):
                continue
            listed.append("/" + path)
            if dropped(path):
                continue
            dest = os.path.join(tree, path)
            if m.isdir():
                os.makedirs(dest, exist_ok=True)
                continue
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            if os.path.isdir(dest) and not os.path.islink(dest):
                continue
            if os.path.lexists(dest):
                os.unlink(dest)
            if m.issym():
                os.symlink(m.linkname, dest)
            elif m.islnk():
                src = os.path.join(tree, canonical(m.linkname))
                if not os.path.exists(src):
                    continue
                os.symlink(os.path.relpath(src, os.path.dirname(dest)), dest)
            elif m.isfile():
                with t.extractfile(m) as f, open(dest, "wb") as out:
                    shutil.copyfileobj(f, out)
                os.chmod(dest, 0o755 if m.mode & 0o111 else 0o644)
            else:
                continue
            kept.append(path)
    control = {}
    with open_tar(control_name, parts[control_name]) as t:
        for m in t.getmembers():
            if m.isfile():
                control[os.path.basename(m.name)] = t.extractfile(m).read()
    return listed, kept, control


def alternatives(tree, chosen, controls):
    best = {}
    for name in sorted(chosen):
        script = controls[name].get("postinst", b"").decode(errors="replace").replace("\\\n", " ")
        for m in re.finditer(r"update-alternatives\s+--install\s+(\S+)\s+(\S+)\s+(\S+)\s+(\d+)((?:\s+--slave\s+\S+\s+\S+\s+\S+)*)", script):
            pairs = [(m[1], m[3])] + re.findall(r"--slave\s+(\S+)\s+\S+\s+(\S+)", m[5])
            if m[2] not in best or int(m[4]) > best[m[2]][0]:
                best[m[2]] = (int(m[4]), pairs)
    made = 0
    for _, pairs in best.values():
        for link, path in pairs:
            dest, src = os.path.join(tree, canonical(link)), os.path.join(tree, canonical(path))
            if "$" in link + path or not os.path.lexists(src) or os.path.lexists(dest) or not os.path.isdir(os.path.dirname(dest)):
                continue
            os.symlink(os.path.relpath(src, os.path.dirname(dest)), dest)
            made += 1
    return made


def relink(tree):
    fixed = 0
    for here, dirs, files in os.walk(tree):
        for f in files + dirs:
            p = os.path.join(here, f)
            if not os.path.islink(p):
                continue
            target = os.readlink(p)
            if not target.startswith("/"):
                continue
            want = os.path.join(tree, canonical(target))
            rel = os.path.relpath(want, here)
            os.unlink(p)
            os.symlink(rel, p)
            fixed += 1
    return fixed


def dangling(tree):
    out = []
    for here, dirs, files in os.walk(tree):
        for f in files + dirs:
            p = os.path.join(here, f)
            if os.path.islink(p) and not os.path.exists(p):
                out.append(os.path.relpath(p, tree))
    return out


def prune_empty(tree):
    for here, dirs, files in os.walk(tree, topdown=False):
        if here != tree and not os.listdir(here) and not os.path.relpath(here, tree).startswith("var/lib/dpkg"):
            os.rmdir(here)


def dpkg_db(tree, chosen, controls, lists):
    info = os.path.join(tree, "var/lib/dpkg/info")
    os.makedirs(info, exist_ok=True)
    for d in ("updates", "triggers", "alternatives", "parts"):
        os.makedirs(os.path.join(tree, "var/lib/dpkg", d), exist_ok=True)
    status = []
    for name in sorted(chosen):
        control = controls[name]
        fields = control.get("control", b"").decode()
        lines = [l for l in fields.splitlines() if l.strip()]
        lines.insert(1, "Status: install ok installed")
        conff = control.get("conffiles", b"").decode().split()
        if conff:
            lines.append("Conffiles:")
            for c in conff:
                p = os.path.join(tree, canonical(c))
                md5 = hashlib.md5(open(p, "rb").read()).hexdigest() if os.path.isfile(p) else "newconffile"
                lines.append(f" {c} {md5}")
        status.append("\n".join(lines))
        with open(os.path.join(info, f"{name}.list"), "w") as f:
            f.write("\n".join(sorted(set(lists[name]))) + "\n")
        for k, v in control.items():
            if k in ("md5sums", "conffiles", "postinst", "preinst", "prerm", "postrm", "triggers", "shlibs", "symbols", "templates", "config"):
                with open(os.path.join(info, f"{name}.{k}"), "wb") as f:
                    f.write(v)
    for n in ("status", "available"):
        with open(os.path.join(tree, "var/lib/dpkg", n), "w") as f:
            f.write("\n\n".join(status) + "\n" if n == "status" else "")
    for n in ("diversions", "statoverride", "triggers/Unincorp"):
        open(os.path.join(tree, "var/lib/dpkg", n), "a").close()


def certificates(tree):
    conf = os.path.join(tree, "etc/ca-certificates.conf")
    base = os.path.join(tree, "usr/share/ca-certificates")
    if not os.path.isdir(base):
        return 0
    names = []
    if os.path.exists(conf):
        names = [l.strip() for l in open(conf) if l.strip() and not l.startswith("#") and not l.startswith("!")]
    else:
        for here, _, files in os.walk(base):
            names += [os.path.relpath(os.path.join(here, f), base) for f in files if f.endswith(".crt")]
    pem = []
    for n in sorted(names):
        p = os.path.join(base, n)
        if os.path.exists(p):
            text = open(p).read()
            pem.append(text if text.endswith("\n") else text + "\n")
    os.makedirs(os.path.join(tree, "etc/ssl/certs"), exist_ok=True)
    with open(os.path.join(tree, "etc/ssl/certs/ca-certificates.crt"), "w") as f:
        f.write("".join(pem))
    if not os.path.exists(conf):
        with open(conf, "w") as f:
            f.write("\n".join(sorted(names)) + "\n")
    return len(pem)


def manifest(tree, chosen, info, digest, mirror):
    out = os.path.join(tree, "usr/share/doc/bramble-compat")
    os.makedirs(out, exist_ok=True)
    lines = [f"# Debian {info.get('Version', '')} ({info.get('Codename', '')}) {ARCH}, from {mirror}", f"# InRelease SHA-256 {digest}", "# binary package\tversion\tsource package\tsource version"]
    sources = {}
    for name in sorted(chosen):
        s = chosen[name]
        src = s.get("Source", name)
        m = re.match(r"^(\S+)(?:\s+\((\S+)\))?", src)
        src_name, src_ver = m[1], m[2] or s["Version"]
        sources[(src_name, src_ver)] = True
        lines.append(f"{name}\t{s['Version']}\t{src_name}\t{src_ver}")
    with open(os.path.join(out, "packages.txt"), "w") as f:
        f.write("\n".join(lines) + "\n")
    with open(os.path.join(out, "sources.txt"), "w") as f:
        f.write("# Debian source packages whose binaries are in this tree; the sources are at\n")
        f.write(f"# {mirror}/pool/main/ (or snapshot.debian.org) under the same name and version\n")
        for (n, v) in sorted(sources):
            f.write(f"{n}\t{v}\n")
    return len(sources)


def wanted(names, skip):
    out = []
    for w in names:
        if os.path.isfile(w):
            out += [l.split("#")[0].strip() for l in open(w) if l.split("#")[0].strip()]
        else:
            out.append(w)
    skip |= {w[1:] for w in out if w.startswith("!")}
    return [w for w in out if not w.startswith("!")]


def build(args):
    info, digest, packages, provides = index(args)
    log(f"Debian {info.get('Version')} {info.get('Codename')}: {len(packages)} packages for {ARCH}")
    skip = set(args.skip or [])
    chosen = resolve(packages, provides, wanted(args.packages, skip), skip)
    log(f"{len(chosen)} packages after dependencies")
    if os.path.exists(args.out):
        shutil.rmtree(args.out)
    os.makedirs(os.path.join(args.out, "usr"))
    for d in MERGED:
        os.makedirs(os.path.join(args.out, "usr", d), exist_ok=True)
        os.symlink(f"usr/{d}", os.path.join(args.out, d))
    controls, lists = {}, {}
    total = 0
    for name in sorted(chosen):
        s = chosen[name]
        deb = cached(args.cache, s["Filename"], f"{args.mirror}/{s['Filename']}", s["SHA256"], int(s["Size"]))
        total += len(deb)
        listed, kept, control = unpack(args.out, name, deb)
        controls[name] = control
        lists[name] = listed
    log(f"unpacked {total >> 20} MiB of .deb files")
    for f in DROP_FILES:
        p = os.path.join(args.out, f)
        if os.path.lexists(p):
            os.unlink(p)
    with open(os.path.join(args.out, "etc/nsswitch.conf"), "w") as f:
        f.write(NSSWITCH)
    log(f"{relink(args.out)} absolute links made relative, {alternatives(args.out, chosen, controls)} alternatives linked")
    n = certificates(args.out)
    if n:
        log(f"{n} CA certificates in /etc/ssl/certs/ca-certificates.crt")
    dpkg_db(args.out, chosen, controls, lists)
    log(f"{manifest(args.out, chosen, info, digest, args.mirror)} source packages listed in usr/share/doc/bramble-compat/sources.txt")
    prune_empty(args.out)
    bad = dangling(args.out)
    if bad:
        log(f"{len(bad)} links point nowhere (dropped files): {', '.join(bad[:8])}{' ...' if len(bad) > 8 else ''}")


def configure(args):
    script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "debroot-configure.sh")
    tree = os.path.abspath(args.tree)
    env = dict(os.environ)
    env["DEB_MULTIARCH"] = {"arm64": "aarch64-linux-gnu", "amd64": "x86_64-linux-gnu", "armhf": "arm-linux-gnueabihf", "i386": "i386-linux-gnu", "riscv64": "riscv64-linux-gnu"}.get(ARCH, ARCH + "-linux-gnu")
    cmd = ["docker", "run", "--rm", "-i", "--platform", PLATFORM.get(ARCH, "linux/" + ARCH), "-e", "DEB_MULTIARCH=" + env["DEB_MULTIARCH"], "-v", f"{tree}:/t", "-v", f"{script}:/configure.sh:ro", args.image, "sh", "/configure.sh"] + args.locales
    r = subprocess.run(cmd, env=env)
    if r.returncode:
        raise SystemExit(f"debroot: the second stage failed ({r.returncode})")


def run(args):
    tree, work = os.path.abspath(args.tree), os.path.abspath(args.work)
    cmd = ["docker", "run", "--rm", "--platform", PLATFORM.get(ARCH, "linux/" + ARCH), "-v", f"{tree}:/t", "-v", f"{work}:/t/work", args.image, "chroot", "/t", "/bin/sh", "-c", "cd /work && " + " ".join(args.command)]
    r = subprocess.run(cmd)
    os.path.isdir(os.path.join(tree, "work")) and not os.listdir(os.path.join(tree, "work")) and os.rmdir(os.path.join(tree, "work"))
    if r.returncode:
        raise SystemExit(f"debroot: {' '.join(args.command)} failed ({r.returncode})")


def owners(tree):
    info = os.path.join(tree, "var/lib/dpkg/info")
    out = {}
    for f in sorted(os.listdir(info)) if os.path.isdir(info) else []:
        if f.endswith(".list"):
            for line in open(os.path.join(info, f)):
                out.setdefault(line.strip().lstrip("/"), f[:-5])
    docs = os.path.join(tree, "usr/share/doc/bramble-compat")
    for f in sorted(os.listdir(docs)) if os.path.isdir(docs) else []:
        if f.endswith(".apart"):
            out.update(line.rstrip("\n").split("\t") for line in open(os.path.join(docs, f)))
    return out


def apart(args):
    """Move what this tree and another package's tree both hold into a folder of this tree's own.

    pkg gives every file one owner, so two programs that both bring Debian's libnspr4 could not be
    installed side by side. The shared libraries go to args.dir, where the program's launcher puts
    them on LD_LIBRARY_PATH, their licences to usr/share/doc/NAME, and what only dpkg or an unused
    device reads is left out. The .apart file says where each moved file came from; pack reads it
    so that the package's .sources still names every Debian package. Run again it does nothing."""
    tree = os.path.abspath(args.tree)
    lower = [os.path.abspath(t) for t in args.lower or []]
    own = owners(tree)
    name = os.path.basename(args.dir)
    moved, left = [], 0
    for rel in list(walk(tree)):
        if any(os.path.lexists(os.path.join(t, rel)) for t in lower) or not any(os.path.lexists(os.path.join(t, rel)) for t in args.beside):
            continue
        src = os.path.join(tree, rel)
        if rel.startswith(("var/lib/dpkg/info/", "usr/share/alsa/")):
            os.unlink(src)
            left += 1
            continue
        if re.match(r"^usr/lib/[a-z0-9_]+-linux-gnu[a-z]*/[^/]+$", rel):
            to = f"{args.dir}/{os.path.basename(rel)}"
        elif rel.startswith("usr/share/doc/") and rel.endswith("/copyright"):
            to = f"usr/share/doc/{name}/{rel.split('/')[3]}/copyright"
        else:
            raise SystemExit(f"debroot: {rel} is in both trees and has no place to go")
        dest = os.path.join(tree, to)
        if os.path.lexists(dest):
            raise SystemExit(f"debroot: {to} is already there")
        if os.path.islink(src) and "/" in os.readlink(src):
            raise SystemExit(f"debroot: {rel} links outside its folder")
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        os.rename(src, dest)
        moved.append((to, own.get(rel, "")))
    if moved:
        with open(os.path.join(tree, f"usr/share/doc/bramble-compat/{name}.apart"), "a") as f:
            f.writelines(f"{to}\t{deb}\n" for to, deb in moved)
        prune_empty(tree)
    log(f"{name}: {len(moved)} files moved to {args.dir}, {left} left out")


def sources_of(tree):
    out = {}
    path = os.path.join(tree, "usr/share/doc/bramble-compat/packages.txt")
    for line in open(path) if os.path.exists(path) else []:
        f = line.rstrip("\n").split("\t")
        if len(f) == 4 and not line.startswith("#"):
            out[f[0]] = f
    return out


def walk(tree):
    for here, dirs, files in os.walk(tree):
        for f in sorted(files + [d for d in dirs if os.path.islink(os.path.join(here, d))]):
            yield os.path.relpath(os.path.join(here, f), tree)


def bins(groups):
    parts = []
    for name, files, size in sorted(groups, key=lambda g: (-g[2], g[0])):
        chunks = [(name, files, size)]
        if size > PART_MAX:
            chunks, cur, n = [], [], 0
            for rel, sz in files:
                if cur and n + sz > PART_MAX:
                    chunks.append((name, cur, n))
                    cur, n = [], 0
                cur.append((rel, sz))
                n += sz
            chunks.append((name, cur, n))
        for c in chunks:
            for p in parts:
                if p["size"] + c[2] <= PART_MAX:
                    break
            else:
                p = {"size": 0, "files": [], "debs": set()}
                parts.append(p)
            p["size"] += c[2]
            p["files"] += c[1]
            p["debs"].add(c[0])
    return parts


def read_pkg(path):
    data = open(path, "rb").read()
    if hashlib.sha512(data[:-64]).digest() != data[-64:]:
        raise SystemExit(f"debroot: {path}: the checksum does not match")
    u32 = lambda at: int.from_bytes(data[at:at + 4], "little")
    lst = data[u32(52):u32(52) + u32(56)].decode()
    at = u32(60)
    files = {}
    for line in lst.splitlines():
        mode, size, path = line.split(" ", 2)
        files[path] = (int(mode, 8), hashlib.sha256(data[at:at + int(size)]).hexdigest())
        at += int(size)
    return files


def verify(out, names, tree, lower):
    have = {}
    for n in names:
        for path, v in read_pkg(os.path.join(out, f"{n}.pkg")).items():
            if path in have:
                raise SystemExit(f"debroot: {path} is in two packages")
            have[path] = v
    prefix = ROOT + "/"
    want = 0
    for rel in walk(tree):
        p = os.path.join(tree, rel)
        if os.path.islink(p) or not os.path.isfile(p) or any(os.path.lexists(os.path.join(t, rel)) for t in lower):
            continue
        want += 1
        got = have.pop(prefix + rel, None)
        if got is None or got[1] != hashlib.sha256(open(p, "rb").read()).hexdigest():
            raise SystemExit(f"debroot: {rel} is {'missing from' if got is None else 'different in'} the packages")
        if got[0] != (0o755 if os.stat(p).st_mode & 0o111 else 0o644):
            raise SystemExit(f"debroot: {rel} has the wrong mode in its package")
    extra = [p for p in have if not p.startswith(prefix + "usr/share/doc/bramble-compat/") and not p.startswith(prefix + LINKS + "/")]
    if extra:
        raise SystemExit(f"debroot: the packages hold files the tree does not: {', '.join(extra[:5])}")
    return want


def pack(args):
    tree = os.path.abspath(args.tree)
    lower = [os.path.abspath(t) for t in args.lower or []]
    own = owners(tree)
    srcs = sources_of(tree)
    groups, links = {}, []
    for rel in walk(tree):
        if any(os.path.lexists(os.path.join(t, rel)) for t in lower):
            continue
        p = os.path.join(tree, rel)
        if os.path.islink(p):
            links.append((rel, os.readlink(p)))
            continue
        if not os.path.isfile(p):
            continue
        groups.setdefault(own.get(rel, ""), []).append((rel, os.path.getsize(p)))
    parts = bins([(n, f, sum(s for _, s in f)) for n, f in groups.items()])
    out = os.path.abspath(args.out)
    stage = os.path.join(out, "stage")
    shutil.rmtree(stage, ignore_errors=True)
    names = [f"{args.name}-{i + 1}" for i in range(len(parts))]
    recipes = []
    # A part whose files changed after it was published gets a higher version of its own (the
    # Debian version plus a fourth number), so an upgrade fetches that part and not all of them.
    bumped = dict(v.split("=", 1) for v in args.part_version or [])
    unknown = set(bumped) - set(names)
    if unknown:
        raise SystemExit(f"debroot: --part-version names no part of this pack: {', '.join(sorted(unknown))}")

    def place(name, files, depends, summary, extra):
        root = os.path.join(stage, name, ROOT)
        for rel in files:
            dest = os.path.join(root, rel)
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            os.link(os.path.join(tree, rel), dest)
        for rel, text in extra.items():
            dest = os.path.join(root, rel)
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            with open(dest, "w") as f:
                f.write(text)
        target = os.path.join(out, f"{name}.pkg")
        version = bumped.get(name, args.version)
        cmd = [args.pack, "--kind", "files", os.path.join(stage, name), target, "--name", name, "--version", version]
        if depends:
            cmd += ["--depends", ",".join(depends)]
        r = subprocess.run(cmd, capture_output=True, text=True)
        if r.returncode:
            raise SystemExit(f"debroot: pack {name}: {r.stderr.strip() or r.stdout.strip()}")
        recipes.append(f"{name} {version} {name}.pkg {summary}")
        log(f"{name}: {os.path.getsize(target) >> 20} MiB, {len(files) + len(extra)} files")

    def manifest_of(debs):
        lines = ["# binary package\tversion\tsource package\tsource version"]
        lines += ["\t".join(srcs[d]) for d in sorted(debs) if d in srcs]
        return "\n".join(lines) + "\n"

    for name, part in zip(names, parts):
        extra = {f"usr/share/doc/bramble-compat/{name}.sources": manifest_of(part["debs"])}
        place(name, [r for r, _ in part["files"]], args.depends or [], f"{args.summary} (part)", extra)
    head = [l for l in open(os.path.join(tree, "usr/share/doc/bramble-compat/packages.txt")) if l.startswith("# Debian") or l.startswith("# InRelease")]
    shipped = set().union(*(part["debs"] for part in parts))
    meta = {f"{LINKS}/{args.name}.links": "".join(f"{l}\t{t}\n" for l, t in sorted(links)), f"usr/share/doc/bramble-compat/{args.name}.sources": "".join(head) + manifest_of(shipped)}
    place(args.name, [], (args.depends or []) + names, args.summary, meta)
    with open(os.path.join(out, f"{args.name}.recipes"), "w") as f:
        f.write("\n".join(recipes) + "\n")
    shutil.rmtree(stage, ignore_errors=True)
    log(f"checked: the {len(names) + 1} packages hold all {verify(out, names + [args.name], tree, lower)} files of the tree and {len(links)} links")


def main():
    global ARCH
    default_arch = ARCH
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--mirror", default=MIRROR)
    b.add_argument("--suite", default=SUITE)
    b.add_argument("--arch", default=default_arch)
    b.add_argument("--cache", required=True)
    b.add_argument("--keyring")
    b.add_argument("--skip", action="append")
    b.add_argument("--out", required=True)
    b.add_argument("packages", nargs="+")
    c = sub.add_parser("configure")
    c.add_argument("--image", default="alpine:3")
    c.add_argument("tree")
    c.add_argument("locales", nargs="*")
    u = sub.add_parser("run")
    u.add_argument("--image", default="alpine:3")
    u.add_argument("tree")
    u.add_argument("work")
    u.add_argument("command", nargs="+")
    k = sub.add_parser("pack")
    k.add_argument("--lower", action="append")
    k.add_argument("--name", required=True)
    k.add_argument("--version", required=True)
    k.add_argument("--part-version", action="append", metavar="PART=VERSION",
                   help="give one part its own version, e.g. debian-firefox-1=153.5.1.1")
    k.add_argument("--summary", required=True)
    k.add_argument("--depends", action="append")
    k.add_argument("--pack", required=True)
    k.add_argument("--out", required=True)
    k.add_argument("tree")
    a = sub.add_parser("apart")
    a.add_argument("--lower", action="append")
    a.add_argument("--beside", action="append", required=True, help="the tree of a program this one must install next to")
    a.add_argument("--dir", required=True, help="the program's own library folder, e.g. usr/lib/thunderbird")
    a.add_argument("tree")
    o = sub.add_parser("sources")
    o.add_argument("--mirror", default=MIRROR)
    o.add_argument("--suite", default=SUITE)
    o.add_argument("--arch", default=default_arch)
    o.add_argument("--cache", required=True)
    o.add_argument("--keyring")
    o.add_argument("--out", required=True)
    o.add_argument("trees", nargs="+")
    r = sub.add_parser("resolve")
    r.add_argument("--mirror", default=MIRROR)
    r.add_argument("--suite", default=SUITE)
    r.add_argument("--arch", default=default_arch)
    r.add_argument("--cache", required=True)
    r.add_argument("--keyring")
    r.add_argument("--skip", action="append")
    r.add_argument("packages", nargs="+")
    args = ap.parse_args()
    ARCH = getattr(args, "arch", default_arch)
    if args.cmd == "build":
        build(args)
    elif args.cmd == "configure":
        configure(args)
    elif args.cmd == "run":
        run(args)
    elif args.cmd == "pack":
        pack(args)
    elif args.cmd == "apart":
        apart(args)
    elif args.cmd == "sources":
        sources(args)
    else:
        info, _, packages, provides = index(args)
        skip = set(args.skip or [])
        chosen = resolve(packages, provides, wanted(args.packages, skip), skip)
        for n in sorted(chosen, key=lambda n: -int(chosen[n].get("Installed-Size", 0))):
            print(f"{int(chosen[n].get('Installed-Size', 0)):8d} KiB  {n} {chosen[n]['Version']}")
        print(f"{sum(int(s.get('Installed-Size', 0)) for s in chosen.values()) >> 10} MiB installed, {len(chosen)} packages")


main()
