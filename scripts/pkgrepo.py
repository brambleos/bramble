#!/usr/bin/env python3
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
VERSION = re.compile(r"^[0-9]+(\.[0-9]+){0,3}$")
APP_MAX = 256 << 20
INDEX_APP_MAX = 64 << 20
FORMAT = "bramble-repo 1"
LARGE_FORMAT = "bramble-repo-large 1"
META_FORMAT = "bramble-meta 1"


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


def build(recipes, repo, key_path, serial=None, info_path=None):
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
    meta = [META_FORMAT, f"serial {serial}"]
    info = read_info(info_path)
    for name, version, path, summary in entries(recipes):
        data = open(path, "rb").read()
        if len(data) > APP_MAX or len(data) < 64:
            sys.exit(f"pkgrepo: {name}: {path} has a bad size ({len(data)} bytes)")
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
    put(repo, [("pool/index-large", LARGE_FORMAT, large), ("pool/meta", None, meta), ("meta", None, meta), ("index", FORMAT, lines)], secret, serial)
    print(f"pkgrepo: serial {serial}, {len(lines) + len(large)} packages ({len(large)} over {INDEX_APP_MAX >> 20} MiB in pool/index-large), key {public_key(secret).hex()}")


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
    if args[:1] == ["keygen"] and len(args) == 2:
        keygen(args[1])
    elif args[:1] == ["public"] and len(args) == 2:
        print(public_key(read_key(args[1])).hex())
    elif args[:1] == ["build"] and len(args) in (4, 5):
        build(args[1], args[2], args[3], int(args[4]) if len(args) == 5 else None, info)
    elif args[:1] == ["sign"] and len(args) == 3:
        print(sign(read_key(args[1]), open(args[2], "rb").read()).hex())
    else:
        sys.exit("usage: pkgrepo.py keygen KEYFILE | public KEYFILE | build RECIPES REPO KEYFILE [SERIAL] [--info PACKAGE-INFO] | sign KEYFILE FILE")


if __name__ == "__main__":
    main()
