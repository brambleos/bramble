#!/usr/bin/env python3
"""Build and sign a package repository for one machine.

A repository is a folder:

    index         the package list, signed with the repository's Ed25519 key
    index.sig     its signature, hex
    meta          the details the Packages app shows for each package, signed
    meta.sig
    pool/         one file per package
    pool/index-large        packages over 64 MiB, the index's serial and key
    pool/index-large.sig
    pool/meta             a copy of meta, because the server serves only index,
                          index.sig and pool/

The line that starts the lists names the machine they belong to: the aarch64
ones are bramble-repo 1, bramble-repo-large 1 and bramble-meta 1, the original
lines and the only ones a repository of a single machine carries, and the
x86_64 ones are bramble-repo-x86_64 1 and its two companions. A list signed
for one machine therefore cannot pass as the other's, whatever else it says.

A repository is for one machine: aarch64 is the default, and the x86_64 one is
built with --arch x86_64, which also puts it under the x86_64/ subfolder of
the folder it is given, so a server holding both keeps the aarch64 one at the
top of the folder and the x86_64 one in its subfolder. Every package in a
repository must be packed for that machine: the machine is the value of the
arch key in the package's manifest, and aarch64 when the key is absent, which
is what a package packed before the key existed means. The manifest claim is
checked against what the package holds: an app holds its program, a files
package its files, and a package holding x86_64 ELF files without the
arch = x86_64 key is refused, because the kernel reads a package without the
key as aarch64 and would never install it. The folder the repository is built
in holds the public key as the file public.key and a README with the pkg repo
line to type for it; the secret key must never sit in the folder, because the
folder is served whole, and a build that finds it there is refused.

A version is the kernel's rule: 1 to 4 dot-separated parts, each 1 to 9
digits. A letter, a fifth part or a ten-digit part fails at pack time and
here, with the package and the version named, so a version the kernel cannot
read never reaches a list.

The index line "package NAME\tVERSION\tSIZE\tDIGEST\tPATH\tSUMMARY" must name
its file, and the path must be exactly pool/NAME-VERSION.app, so a line cannot
point at a file it does not describe. SIZE and DIGEST are the file's, checked
when a package is installed; the signature covers the whole list.
"""
import hashlib
import os
import re
import struct
import sys
import time

P = 2**255 - 19
Q = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, P - 2, P) % P
SQRT_M1 = pow(2, (P - 1) // 4, P)
NAME = re.compile(r"^[a-z0-9][a-z0-9-]{0,31}$")
VERSION = re.compile(r"^([0-9]{1,9})(\.[0-9]{1,9}){0,3}$")
APP_MAX = 256 << 20
INDEX_APP_MAX = 64 << 20
ARCHES = ("aarch64", "x86_64")
FORMAT = "bramble-repo 1"
LARGE_FORMAT = "bramble-repo-large 1"
META_FORMAT = "bramble-meta 1"
X86_FORMAT = "bramble-repo-x86_64 1"
X86_LARGE_FORMAT = "bramble-repo-large-x86_64 1"
X86_META_FORMAT = "bramble-meta-x86_64 1"


def formats(arch):
    """The three list lines of the repository of the machine given: the
    aarch64 ones are the original lines, and the x86_64 ones name the
    machine, so a list signed for the other machine cannot pass for them."""
    if arch == "aarch64":
        return (FORMAT, LARGE_FORMAT, META_FORMAT)
    if arch == "x86_64":
        return (X86_FORMAT, X86_LARGE_FORMAT, X86_META_FORMAT)
    sys.exit(f"pkgrepo: --arch must be one of {', '.join(ARCHES)}, not {arch}")


def package_arch(data):
    """The machine a package was packed for: the value of the arch key in its
    manifest, or aarch64 when the key is absent, which is what a package
    packed before the key existed means."""
    (m_at, m_len) = struct.unpack_from("<2I", data, 44)
    if m_at < 96 or m_at + m_len > len(data):
        sys.exit(f"pkgrepo: the manifest of the package is outside the file")
    arch = manifest(data, 44).get("arch", "aarch64")
    if arch not in ARCHES:
        sys.exit(f"pkgrepo: the manifest arch {arch!r} is not one of {', '.join(ARCHES)}")
    return arch


def _elf_machine_at(data, at):
    if data[at:at + 4] != b"\x7fELF" or data[at + 4] != 2 or data[at + 5] != 1:
        return None
    machine = struct.unpack_from("<H", data, at + 18)[0]
    if machine == 183:
        return "aarch64"
    if machine == 62:
        return "x86_64"
    return None


def elf_machine(data):
    """The machine of the ELF files the package holds: the program of an app
    package, or the first ELF file a files package carries. None for a package
    of pure data, which the machine of the manifest alone decides."""
    kind = struct.unpack_from("<H", data, 8)[0]
    if kind == 1:
        # The image of an app starts where the program's bytes begin, a little
        # past the manifest and its tables; the first ELF magic past the header
        # is its start.
        at = data.find(b"\x7fELF", 96, 96 + (1 << 20))
        return _elf_machine_at(data, at) if at >= 0 else None
    (l_at, l_len) = struct.unpack_from("<2I", data, 52)
    (d_at, _) = struct.unpack_from("<2I", data, 60)
    at = d_at
    for line in data[l_at:l_at + l_len].decode(errors="replace").splitlines():
        parts = line.split(" ")
        if len(parts) != 3 or not parts[1].isdigit():
            continue
        held = _elf_machine_at(data, at)
        if held is not None:
            return held
        at += int(parts[1])
    return None


def add(p, q):
    a = (p[1] - p[0]) * (q[1] - q[0]) % P
    b = (p[1] + p[0]) * (q[1] + q[0]) % P
    c = 2 * p[3] * q[3] * D % P
    d = 2 * p[2] * q[2] % P
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % P, g * h % P, f * g % P, e * h % P)


def mul(s, p):
    r = (0, 1, 1, 0)
    while s > 0:
        if s & 1:
            r = add(r, p)
        p = add(p, p)
        s >>= 1
    return r


def recover_x(y, sign):
    x2 = (y * y - 1) * pow(D * y * y + 1, P - 2, P) % P
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P:
        x = x * SQRT_M1 % P
    if (x & 1) != sign:
        x = P - x
    return x


GY = 4 * pow(5, P - 2, P) % P
GX = recover_x(GY, 0)
G = (GX, GY, 1, GX * GY % P)


def compress(p):
    zi = pow(p[2], P - 2, P)
    x, y = p[0] * zi % P, p[1] * zi % P
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def expand(secret):
    h = hashlib.sha512(secret).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    return a, h[32:]


def count_index(path):
    """(serial, package count) read off an index file's own lines."""
    lines = open(path, encoding="utf-8").read().splitlines()
    serial = next((l.split(" ")[1] for l in lines if l.startswith("serial ")), "?")
    return serial, sum(1 for l in lines if l.startswith("package "))


def public_key(secret):
    return compress(mul(expand(secret)[0], G))


def sign(secret, msg):
    a, prefix = expand(secret)
    pub = compress(mul(a, G))
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % Q
    big_r = compress(mul(r, G))
    h = int.from_bytes(hashlib.sha512(big_r + pub + msg).digest(), "little") % Q
    return big_r + ((r + h * a) % Q).to_bytes(32, "little")


def read_key(path):
    data = open(path).read().strip()
    secret = bytes.fromhex(data)
    if len(secret) != 32:
        sys.exit(f"pkgrepo: {path} does not hold a 32-byte key in hex")
    return secret


def keygen(path):
    if os.path.exists(path):
        sys.exit(f"pkgrepo: {path} already exists; refusing to replace a signing key")
    secret = os.urandom(32)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(secret.hex() + "\n")
    print(public_key(secret).hex())


def entries(recipes):
    out = []
    for line in open(recipes):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 3)
        if len(parts) < 4:
            sys.exit(f"pkgrepo: {recipes}: need NAME VERSION FILE SUMMARY: {line}")
        name, version, path, summary = parts
        if not NAME.match(name):
            sys.exit(f"pkgrepo: bad package name {name!r}")
        if not VERSION.match(version):
            sys.exit(f"pkgrepo: {name}: bad version {version!r}")
        if any(c in summary for c in "\t\r\n") or len(summary) > 200:
            sys.exit(f"pkgrepo: {name}: the summary must be one short line")
        out.append((name, version, os.path.join(os.path.dirname(os.path.abspath(recipes)), path), summary))
    names = [e[0] for e in out]
    if len(set(names)) != len(names):
        sys.exit("pkgrepo: a package is listed twice")
    return out


def manifest(data, at):
    m_at, m_len = struct.unpack_from("<2I", data, at)
    out = {}
    for line in data[m_at:m_at + m_len].decode(errors="replace").splitlines():
        k, _, v = line.partition("=")
        if k.strip():
            out[k.strip()] = v.strip().strip('"')
    return out


def describe(name, data, needs=()):
    if struct.unpack_from("<H", data, 8)[0] == 2:
        m = manifest(data, 44)
        l_at, l_len = struct.unpack_from("<2I", data, 52)
        paths = [line.split(" ", 2)[2] for line in data[l_at:l_at + l_len].decode().splitlines() if line.count(" ") >= 2]
        commands = sorted(p[len("usr/bin/"):] for p in paths if p.startswith("usr/bin/") and "/" not in p[len("usr/bin/"):])
        needs = [d.strip() for d in m.get("depends", "").split(",") if d.strip()]
        return ("tool" if commands else "library"), needs, commands
    perms = [p.strip() for p in manifest(data, 44).get("permissions", "").split(",")]
    return ("app", list(needs), []) if "window" in perms else ("tool", list(needs), [name])


def read_info(path):
    info = {}
    if path:
        for line in open(path):
            if line.startswith("#") or not line.strip():
                continue
            f = line.rstrip("\n").split("\t")
            if len(f) not in (3, 4) or "\r" in line or len(f[1]) > 40 or len(f[2]) > 80:
                sys.exit(f"pkgrepo: {path}: need NAME, CATEGORY, LICENCE and perhaps NEEDS separated by tabs: {line.strip()}")
            needs = [n.strip() for n in f[3].split(",") if n.strip()] if len(f) == 4 else []
            if any(not NAME.match(n) or n == f[0] for n in needs):
                sys.exit(f"pkgrepo: {path}: {f[0]} needs a bad package name: {f[3]}")
            info[f[0]] = (f[1], f[2], needs)
    return info


def build(recipes, repo, key_path, serial=None, info_path=None, arch="aarch64"):
    fmt, large_fmt, meta_fmt = formats(arch)
    folder = os.path.abspath(repo)
    key_abs = os.path.abspath(key_path)
    if key_abs == folder or key_abs.startswith(folder + os.sep):
        sys.exit(f"pkgrepo: the secret key {key_path} lies inside the repository folder {folder}; the folder is served whole, so the key may never sit in it")
    if arch == "x86_64":
        repo = os.path.join(repo, "x86_64")
    secret = read_key(key_path)
    pool = os.path.join(repo, "pool")
    os.makedirs(pool, exist_ok=True)
    forced = serial is not None
    serial = serial or int(time.time())
    old = os.path.join(repo, "index")
    if not forced and os.path.exists(old):
        m = re.search(r"^serial (\d+)$", open(old).read(), re.M)
        if m and int(m[1]) >= serial:
            serial = int(m[1]) + 1
    lines, large = [], []
    meta = [meta_fmt, f"serial {serial}"]
    info = read_info(info_path)
    for name, version, path, summary in entries(recipes):
        data = open(path, "rb").read()
        if len(data) > APP_MAX or len(data) < 64:
            sys.exit(f"pkgrepo: {name}: {path} has a bad size ({len(data)} bytes)")
        claimed = package_arch(data)
        held = elf_machine(data)
        if claimed != arch:
            # The gap this exists to close: the ELF is x86_64, the manifest
            # carries no arch key, so the kernel reads the package as aarch64
            # and would refuse it at install time. The reason says so.
            if arch == "x86_64" and claimed == "aarch64" and held == "x86_64":
                sys.exit(f"pkgrepo: {name} holds x86_64 programs but does not carry the arch = x86_64 key; repack it with a packer that writes the key")
            sys.exit(f"pkgrepo: {name} is a package for {claimed}; this repository is for {arch}")
        if held is not None and held != arch:
            sys.exit(f"pkgrepo: {name} holds {held} programs; this repository is for {arch}")
        file = f"{name}-{version}.app"
        target = os.path.join(pool, file)
        if os.path.exists(target) and open(target, "rb").read() != data:
            sys.exit(f"pkgrepo: {name} {version} is already published with different contents; raise the version")
        tmp = target + ".part"
        with open(tmp, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, target)
        digest = hashlib.sha512(data).hexdigest()
        (large if len(data) > INDEX_APP_MAX else lines).append(f"package {name}\t{version}\t{len(data)}\t{digest}\tpool/{file}\t{summary}")
        category, licence, wanted = info.get(name, ("", "", []))
        if wanted and struct.unpack_from("<H", data, 8)[0] == 2:
            sys.exit(f"pkgrepo: {name} is a files package; give its needs with pack --depends, not in {info_path}")
        kind, needs, commands = describe(name, data, wanted)
        meta.append(f"meta {name}\t{kind}\t{category}\t{licence}\t{','.join(needs)}\t{','.join(commands)}")
    put(repo, [("pool/index-large", large_fmt, large), ("pool/meta", None, meta), ("meta", None, meta), ("index", fmt, lines)], secret, serial)
    # The public key sits in the folder as a file, beside a README with the
    # exact pkg repo line to type for it; the secret stays out, because the
    # folder is served whole. A folder that holds both machines' repositories
    # gets the two-machine text, whatever half was built last: the aarch64
    # half sits at the top of the folder and the x86_64 one in its x86_64/
    # folder, and both are signed with the one key in public.key.
    pub = public_key(secret).hex()
    aarch_at_root = os.path.exists(os.path.join(folder, "index"))
    x86_in_sub = os.path.exists(os.path.join(folder, "x86_64", "index"))
    if aarch_at_root and x86_in_sub:
        top = count_index(os.path.join(folder, "index"))
        sub = count_index(os.path.join(folder, "x86_64", "index"))
        readme = "\n".join([
            f"Bramble two-machine repository: aarch64 with {top[1]} packages (serial {top[0]}) at the top of the served folder,",
            f"x86_64 with {sub[1]} packages (serial {sub[0]}) in its x86_64/ folder. Both halves are signed with the key in public.key.",
            "On the machine, type:",
            "",
            f"    pkg repo http://REPO-HOST:PORT/ {pub}",
            "    pkg update",
            "",
            "Each machine reads only its own half: the aarch64 one the lists at the top of the folder, the x86_64 one the lists in the x86_64/ folder.",
            "",
        ])
    else:
        where = "at the top of the served folder" if arch == "aarch64" else "in the x86_64/ folder of the served folder"
        readme = "\n".join([
            f"Bramble {arch} repository: {len(lines) + len(large)} packages, serial {serial}.",
            "",
            f"This repository sits {where}. Its lists are signed with the public key in public.key. On the machine, type:",
            "",
            f"    pkg repo http://REPO-HOST:PORT/ {pub}",
            "    pkg update",
            "",
        ])
    for fname, text in (("public.key", pub + "\n"), ("README.md", readme)):
        target = os.path.join(folder, fname)
        with open(target + ".part", "w") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        os.replace(target + ".part", target)
    print(f"pkgrepo: serial {serial}, {len(lines) + len(large)} packages ({len(large)} over {INDEX_APP_MAX >> 20} MiB in pool/index-large), key {pub}")


def put(repo, files, secret, serial):
    for path, head, body in files:
        text = ("\n".join(([head, f"serial {serial}"] if head else []) + body) + "\n").encode()
        target = os.path.join(repo, path)
        for name, data in ((target + ".sig", (sign(secret, text).hex() + "\n").encode()), (target, text)):
            with open(name + ".part", "wb") as f:
                f.write(data)
                f.flush()
                os.fsync(f.fileno())
            os.replace(name + ".part", name)


def main():
    args = sys.argv[1:]
    info = None
    if "--info" in args:
        i = args.index("--info")
        info = args[i + 1]
        del args[i:i + 2]
    arch = "aarch64"
    if "--arch" in args:
        i = args.index("--arch")
        arch = args[i + 1]
        del args[i:i + 2]
    if args[:1] == ["keygen"] and len(args) == 2:
        keygen(args[1])
    elif args[:1] == ["public"] and len(args) == 2:
        print(public_key(read_key(args[1])).hex())
    elif args[:1] == ["build"] and len(args) in (4, 5):
        build(args[1], args[2], args[3], int(args[4]) if len(args) == 5 else None, info, arch)
    elif args[:1] == ["sign"] and len(args) == 3:
        print(sign(read_key(args[1]), open(args[2], "rb").read()).hex())
    else:
        sys.exit("usage: pkgrepo.py keygen KEYFILE | public KEYFILE | build RECIPES REPO KEYFILE [SERIAL] [--info PACKAGE-INFO] [--arch aarch64|x86_64] | sign KEYFILE FILE")


if __name__ == "__main__":
    main()
