#!/usr/bin/env python3
import hashlib
import importlib.util
import json
import os
import re
import shutil
import struct
import sys
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("pkgrepo", os.path.join(HERE, "pkgrepo.py"))
repo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(repo)

PKG_RS = os.path.join(HERE, "..", "src", "shell", "pkg.rs")
NAME = re.compile(r"^[a-z0-9][a-z0-9-]{0,31}$")
INDEX_MAX = 1 << 20
HELD = {"notes", "vlc", "vlc-bin", "browser", "cog", "cog-libs", "wpewebkit", "webkit-libs", "web-fonts", "icu"}
APP_MAX = 64 << 20
LARGE_MAX = 256 << 20
MAGIC = b"BRAMBLE\0"
SOURCES = ("tar.xz", "tar.gz", "tar.bz2")
GPL = {
    "nano": "GPL-3.0-or-later",
    "tar": "GPL-3.0-or-later",
    "gzip": "GPL-3.0-or-later",
    "gdb": "GPL-3.0-or-later",
    "git": "GPL-2.0-only",
    "make": "GPL-3.0-or-later",
    "rsync": "GPL-3.0-or-later",
    "sshpass": "GPL-2.0-or-later",
    "strace": "LGPL-2.1-or-later",
    "ffmpeg": "LGPL-2.1-or-later",
    "mpg123": "LGPL-2.1",
    "fribidi": "LGPL-2.1-or-later",
    "libebml": "LGPL-2.1-or-later",
    "libmatroska": "LGPL-2.1-or-later",
    "libdvbpsi": "LGPL-2.1-or-later",
    "taglib": "LGPL-2.1 or MPL-1.1",
    "wpewebkit": "LGPL-2.1, BSD-2-Clause and BSD-3-Clause",
    "webkit-libs": "LGPL-2.1-or-later and LGPL-2.0-or-later libraries, and GCC's runtime libraries under GPL-3.0 with the GCC Runtime Library Exception",
}
PARTS = {"webkit-libs": ("glib", "libsoup", "glib-networking", "libgcrypt", "libgpg-error", "libtasn1", "libstdcxx")}


def fail(why):
    sys.exit(f"preinstall: {why}")


def built_in():
    text = open(PKG_RS).read()
    key = re.search(r'pub const KEY: &str = "([0-9a-f]{64})"', text)
    url = re.search(r'const DEFAULT_URL: &str = "([^"]+)"', text)
    if not key or not url:
        fail(f"cannot find KEY and DEFAULT_URL in {PKG_RS}")
    return url[1], bytes.fromhex(key[1])


def point(b):
    y = int.from_bytes(b, "little") & ((1 << 255) - 1)
    if y >= repo.P:
        return None
    x2 = (y * y - 1) * pow(repo.D * y * y + 1, repo.P - 2, repo.P) % repo.P
    x = pow(x2, (repo.P + 3) // 8, repo.P)
    if (x * x - x2) % repo.P:
        x = x * repo.SQRT_M1 % repo.P
    if (x * x - x2) % repo.P or (x == 0 and b[31] >> 7):
        return None
    if (x & 1) != b[31] >> 7:
        x = repo.P - x
    return (x, y, 1, x * y % repo.P)


def verify(key, msg, sig):
    a, r = point(key), point(sig[:32])
    s = int.from_bytes(sig[32:], "little")
    if a is None or r is None or s >= repo.Q:
        return False
    h = int.from_bytes(hashlib.sha512(sig[:32] + key + msg).digest(), "little") % repo.Q
    return repo.compress(repo.mul(s, repo.G)) == repo.compress(repo.add(r, repo.mul(h, a)))


def version_ok(v):
    parts = v.split(".")
    return 1 <= len(parts) <= 4 and all(p.isdigit() and len(p) <= 9 for p in parts)


def parse_index(text, fmt=repo.FORMAT, limit=APP_MAX):
    lines = text.split("\n")
    if lines[0] != fmt:
        fail("the index is not in a format this Bramble understands")
    m = re.fullmatch(r"serial (\d+)", lines[1] if len(lines) > 1 else "")
    if not m:
        fail("the index has no serial number")
    packages = {}
    for line in lines[2:]:
        if not line:
            continue
        if not line.startswith("package "):
            fail(f"the index has a line it does not understand: {line}")
        f = line[len("package "):].split("\t")
        if len(f) != 6:
            fail(f"the index has a broken package line: {line}")
        name, version, size, digest, path, summary = f
        if not NAME.match(name) or not version_ok(version):
            fail(f"the index has a bad package name or version: {name} {version}")
        if not size.isdigit() or not 0 < int(size) <= limit or not re.fullmatch(r"[0-9a-f]{128}", digest):
            fail(f"{name}: bad size or checksum in the index")
        if path != f"pool/{name}-{version}.app":
            fail(f"{name}: the download path {path} is not allowed")
        if name in packages:
            fail(f"{name} is listed twice")
        packages[name] = {"name": name, "version": version, "size": int(size), "digest": digest, "summary": summary}
    return int(m[1]), packages


def get(url, limit):
    req = urllib.request.Request(url, headers={"User-Agent": "bramble-preinstall"})
    with urllib.request.urlopen(req, timeout=60) as r:
        data = r.read(limit + 1)
    if len(data) > limit:
        raise OSError(f"{url} is larger than {limit} bytes")
    return data


def head(url):
    req = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "bramble-preinstall"})
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            return r.status == 200
    except (urllib.error.URLError, OSError):
        return False


def repo_sub(arch):
    """The folder of the repository of the machine given inside the root of
    the repository: the aarch64 one is at the root, as it always has been,
    and the x86_64 one lives in the x86_64/ folder of it."""
    return "x86_64/" if arch == "x86_64" else ""


def fetch_index(url, key, cache, arch="aarch64"):
    sub = repo_sub(arch)
    have = os.path.join(cache, sub, "index")
    old = None
    if os.path.exists(have) and os.path.exists(have + ".sig"):
        text, sig = open(have, "rb").read(), open(have + ".sig", "rb").read()
        if verify(key, text, bytes.fromhex(sig.decode().strip())):
            old = text
    try:
        text = get(url + sub + "index", INDEX_MAX)
        sig = get(url + sub + "index.sig", 1024)
    except (urllib.error.URLError, OSError) as e:
        if old is None:
            fail(f"cannot fetch {url}index ({e}) and there is no index in {cache} yet")
        print(f"preinstall: {url} is out of reach ({e}); using the index fetched before")
        return old
    try:
        sig_bytes = bytes.fromhex(sig.decode().strip())
    except ValueError:
        fail("the index signature is unreadable")
    if len(sig_bytes) != 64 or not verify(key, text, sig_bytes):
        fail("the index signature does not match the repository key built into the kernel")
    serial, _ = parse_index(text.decode(), repo.formats(arch)[0])
    if old is not None and serial < parse_index(old.decode(), repo.formats(arch)[0])[0]:
        fail(f"the repository sent an older index (serial {serial}); refusing it")
    cdir = os.path.join(cache, sub)
    os.makedirs(cdir, exist_ok=True)
    for name, data in (("index", text), ("index.sig", sig)):
        with open(os.path.join(cdir, name + ".part"), "wb") as f:
            f.write(data)
        os.replace(os.path.join(cdir, name + ".part"), os.path.join(cdir, name))
    return text


def fetch_large(url, key, cache, serial, arch="aarch64"):
    sub = repo_sub(arch)
    try:
        text = get(url + sub + "pool/index-large", INDEX_MAX)
        sig = get(url + sub + "pool/index-large.sig", 1024)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return {}
        print(f"preinstall: the list of large packages at {url} is out of reach ({e}); packages over 64 MiB are left out")
        return {}
    except (urllib.error.URLError, OSError) as e:
        print(f"preinstall: the list of large packages at {url} is out of reach ({e}); packages over 64 MiB are left out")
        return {}
    return checked_large(text, sig, key, serial, url + sub + "pool/index-large", arch)


def checked_large(text, sig, key, serial, where, arch="aarch64"):
    try:
        sig_bytes = bytes.fromhex(sig.decode().strip())
    except ValueError:
        fail(f"the signature of {where} is unreadable")
    if len(sig_bytes) != 64 or not verify(key, text, sig_bytes):
        fail(f"the signature of {where} does not match the repository key")
    got, packages = parse_index(text.decode(), repo.formats(arch)[1], LARGE_MAX)
    if got != serial:
        fail(f"{where} has serial {got}, not the index's {serial}")
    return packages


def public_of(key):
    if re.fullmatch(r"[0-9a-f]{64}", key):
        return bytes.fromhex(key)
    if not os.path.isfile(key):
        fail(f"the local repository key {key} is neither a public key nor a key file")
    return repo.public_key(repo.read_key(key))


def local_repo(where, key, arch="aarch64"):
    root = os.path.abspath(where)
    # A repository built for x86_64 keeps its lists in the x86_64/ folder of
    # the folder it was given; aarch64 is at the root, as it always has been.
    where = os.path.join(root, "x86_64") if arch == "x86_64" else root
    key = public_of(key)

    def signed(rel, limit):
        path = os.path.join(where, rel)
        if not os.path.isfile(path) or not os.path.isfile(path + ".sig"):
            return None
        text = open(path, "rb").read()
        if len(text) > limit:
            fail(f"{path} is larger than {limit} bytes")
        try:
            sig = bytes.fromhex(open(path + ".sig", "rb").read().decode().strip())
        except ValueError:
            fail(f"the signature of {path} is unreadable")
        if len(sig) != 64 or not verify(key, text, sig):
            fail(f"{path} is not signed by the local repository key")
        return text

    text = signed("index", INDEX_MAX)
    if text is None:
        fail(f"{where} has no signed index; build it with pkgrepo.py build")
    serial, packages = parse_index(text.decode(), repo.formats(arch)[0])
    large = signed("pool/index-large", INDEX_MAX)
    if large is not None:
        got, more = parse_index(large.decode(), repo.formats(arch)[1], LARGE_MAX)
        if got != serial:
            fail(f"{where}/pool/index-large does not belong to its index")
        for name, p in more.items():
            if name in packages:
                fail(f"{name} is listed twice in {where}")
            packages[name] = p
    needs = {}
    meta = signed("pool/meta", INDEX_MAX) or signed("meta", INDEX_MAX)
    for line in (meta or b"").decode().splitlines()[2:]:
        f = line[len("meta "):].split("\t") if line.startswith("meta ") else []
        if len(f) >= 5:
            needs[f[0]] = [n for n in f[4].split(",") if n]
    for p in packages.values():
        p.update(local=root, needs=needs.get(p["name"], []))
    return serial, packages


def tree(data, where):
    if len(data) < 160 or data[:8] != MAGIC or hashlib.sha512(data[:-64]).digest() != data[-64:]:
        fail(f"{where} is not a Bramble package or is damaged")
    if struct.unpack_from("<H", data, 8)[0] != 2:
        return None
    m_at, m_len, l_at, l_len, d_at, d_len = struct.unpack_from("<6I", data, 44)
    manifest = {}
    for line in data[m_at:m_at + m_len].decode().splitlines():
        if line.strip():
            k, _, v = line.partition("=")
            manifest[k.strip()] = v.strip()
    files, at = [], d_at
    for line in data[l_at:l_at + l_len].decode().splitlines():
        mode, size, path = line.split(" ", 2)
        if mode not in ("644", "755") or not path.startswith("usr/") or any(p in ("", ".", "..") for p in path.split("/")):
            fail(f"{where}: bad file list line {line}")
        files.append((path, int(size)))
        at += int(size)
    if at != d_at + d_len or manifest.get("kind") != "files":
        fail(f"{where}: the file list does not match the file data")
    depends = [d.strip() for d in manifest.get("depends", "").split(",") if d.strip()]
    return {"name": manifest.get("name"), "version": manifest.get("version"), "depends": depends, "files": files}


def download(url, p, cache, arch="aarch64"):
    sub = repo_sub(arch)
    if p.get("local"):
        path = os.path.join(p["local"], sub, "pool", f"{p['name']}-{p['version']}.app")
        data = open(path, "rb").read() if os.path.isfile(path) else b""
        if len(data) != p["size"] or hashlib.sha512(data).hexdigest() != p["digest"]:
            fail(f"{path} does not match the signed checksum in its local repository")
        return path, data
    pool = os.path.join(cache, sub, "pool")
    os.makedirs(pool, exist_ok=True)
    path = os.path.join(pool, f"{p['name']}-{p['version']}.app")
    if os.path.exists(path):
        data = open(path, "rb").read()
        if len(data) == p["size"] and hashlib.sha512(data).hexdigest() == p["digest"]:
            return path, data
    print(f"preinstall: downloading {p['name']} {p['version']} ({p['size'] >> 10} KiB)")
    data = get(f"{url}{sub}pool/{p['name']}-{p['version']}.app", p["size"])
    if len(data) != p["size"]:
        fail(f"{p['name']}: got {len(data)} bytes, expected {p['size']}")
    if hashlib.sha512(data).hexdigest() != p["digest"]:
        fail(f"{p['name']}: the download does not match the signed checksum")
    with open(path + ".part", "wb") as f:
        f.write(data)
    os.replace(path + ".part", path)
    return path, data


def clashes(chosen, ports_usr):
    owner = {}
    for p in chosen:
        for path, _ in p["tree"]["files"] if p["tree"] else []:
            if path in owner:
                fail(f"{p['name']}: /{path} also belongs to {owner[path]}")
            owner[path] = p["name"]
    dirs = {"/".join(path.split("/")[:i]) for path in owner for i in range(1, path.count("/") + 1)}
    for path, name in owner.items():
        if path in dirs:
            fail(f"{name}: /{path} is a file in one package and a folder in another")
        rel = path[len("usr/"):].split("/")
        for i in range(1, len(rel) + 1):
            base = os.path.join(ports_usr, *rel[:i])
            if not os.path.lexists(base):
                break
            if i == len(rel) or not os.path.isdir(base):
                fail(f"{name}: /{path} clashes with /usr/{'/'.join(rel[:i])} in the base system, so pkg would refuse it")


def upstream(name, version):
    path = os.path.join(HERE, "..", "sdk", "ports", name, "build.sh")
    if not os.path.exists(path):
        return None
    text = open(path).read()
    names = dict(re.findall(r"^\s*(\w+)=([^\s;\"'$]+)\s*$", text, re.M))
    for link in re.findall(r"https://[^\s\"']+\.tar\.(?:xz|gz|bz2)", text):
        link = re.sub(r"\$\{?(\w+)\}?", lambda m: names.get(m[1], m[0]), link)
        if "$" not in link and f"-{version}.tar." in link:
            return link
    return None


def parts(name):
    found = []
    for port in PARTS.get(name, ()):
        text = open(os.path.join(HERE, "..", "sdk", "ports", port, "build.sh")).read()
        version = re.search(r"^version=(\S+)$", text, re.M)
        if version:
            found += [t.replace("$version", version[1]) for t in re.findall(r'bramble_browser_get "([^"$]*\$version[^"]*)"', text)]
        if "gcc/sources" in text:
            found += [line.split()[1] for line in open(os.path.join(HERE, "..", "sdk", "ports", "gcc", "sources")) if line.split()[1].startswith("gcc-")]
    return found


def notice(url, chosen, cache, arch="aarch64"):
    sub = repo_sub(arch)
    probe_file = os.path.join(cache, sub, "sources.json")
    os.makedirs(os.path.dirname(probe_file), exist_ok=True)
    probed = json.load(open(probe_file)) if os.path.exists(probe_file) else {}
    lines = [
        "Sources for the packages preinstalled on this card under the GNU GPL and LGPL",
        "",
        "These packages were installed with pkg from the Bramble package repository when the card image",
        "was built. Their licence texts, where a package carries them, are in /usr/share/licenses/NAME;",
        f"the source tarballs and build scripts are served by the repository at {url}pool/src/.",
        "Every build script in the Bramble source tree, sdk/ports/NAME/build.sh, names its upstream",
        "tarball and pins its SHA-256.",
        "",
    ]
    missing = []
    for p in sorted(chosen, key=lambda p: p["name"]):
        if p["name"] not in GPL:
            continue
        key = f"{p['name']}-{p['version']}"
        if key not in probed:
            found = [f"{key}.{ext}" for ext in SOURCES if head(f"{url}pool/src/{key}.{ext}")]
            found += [t for t in parts(p["name"]) if head(f"{url}pool/src/{t}")]
            found += [f"{p['name']}-build.sh"] if head(f"{url}pool/src/{p['name']}-build.sh") else []
            probed[key] = found
        lines.append(f"{p['name']} {p['version']} ({GPL[p['name']]})")
        for f in probed[key]:
            lines.append(f"    {url}pool/src/{f}")
        absent = [t for t in parts(p["name"]) if t not in probed[key]]
        if absent:
            missing.append(f"{p['name']} {p['version']} ({', '.join(absent)})")
        if not any(f.endswith(SOURCES) for f in probed[key]):
            missing.append(f"{p['name']} {p['version']}")
            link = upstream(p["name"], p["version"])
            lines.append(f"    not in pool/src yet; built from {link}" if link else "    not in pool/src yet")
    with open(probe_file, "w") as f:
        json.dump({k: v for k, v in probed.items() if any(x.endswith(SOURCES) for x in v)}, f)
    return "\n".join(lines) + "\n", missing


def main():
    args = sys.argv[1:]
    url, key = built_in()
    if "--repo" in args:
        i = args.index("--repo")
        url = args[i + 1]
        del args[i:i + 2]
    locals_ = []
    while "--local" in args:
        i = args.index("--local")
        if len(args) < i + 3:
            fail("--local needs a repository folder and its key")
        locals_.append((args[i + 1], args[i + 2]))
        del args[i:i + 3]
    arch = "aarch64"
    if "--arch" in args:
        i = args.index("--arch")
        arch = args[i + 1]
        if arch not in repo.ARCHES:
            fail(f"--arch must be one of {', '.join(repo.ARCHES)}, not {arch}")
        del args[i:i + 2]
    url = url if url.endswith("/") else url + "/"
    if len(args) != 3:
        fail("usage: preinstall.py DIR all|none|NAME... PORTS_USR [--repo URL] [--local REPO KEY]... [--arch aarch64|x86_64]")
    out, ports_usr = os.path.abspath(args[0]), os.path.abspath(args[2])
    want = args[1].split()
    cache = os.path.join(out, "cache")
    os.makedirs(cache, exist_ok=True)
    text, serial, index = None, None, {}
    if want != ["none"]:
        text = fetch_index(url, key, cache, arch)
        serial, index = parse_index(text.decode(), repo.formats(arch)[0])
        for name, p in fetch_large(url, key, cache, serial, arch).items():
            if name in index:
                fail(f"{name} is listed twice by {url}")
            index[name] = p
    local = {}
    for where, k in locals_:
        _, found = local_repo(where, k, arch)
        for name, p in found.items():
            if name in local:
                fail(f"{name} is in two local repositories; give it one home")
            if name in index and p["digest"] != index[name]["digest"]:
                print(f"preinstall: {name} {p['version']} from {where} takes the place of the server's {index[name]['version']}")
            local[name] = p
    if want == ["all"]:
        names = [n for n in index if n not in HELD]
    elif want == ["none"]:
        names = []
    else:
        names = want
    names += sorted(local)
    for n in names:
        if n in HELD:
            fail(f"{n} is held back from card images")
    chosen, seen, mismatch = [], set(), []
    while names:
        name = names.pop(0)
        if name in seen:
            continue
        seen.add(name)
        if name not in index and name not in local:
            fail(f"no repository has a package called {name}" if local else f"the repository has no package called {name}")
        p = dict(local.get(name) or index[name])
        path, data = download(url, p, cache, arch)
        t = tree(data, path)
        if t and t["name"] != name:
            fail(f"{path} calls itself {t['name']}, not {name}")
        if t and t["version"] != p["version"]:
            mismatch.append(f"{name} {p['version']} calls itself {t['version']} inside, so pkg install {name} on Bramble refuses it; it is preinstalled as {p['version']}, which its signed checksum covers")
        p.update(tree=t, path=path)
        chosen.append(p)
        for d in (t["depends"] if t else []) + p.get("needs", []):
            if d not in index and d not in local:
                fail(f"{name} needs {d}, which {'no repository' if local else 'the repository'} has")
            names.append(d)
    clashes(chosen, ports_usr)
    bundle = os.path.join(out, "bundle")
    shutil.rmtree(bundle, ignore_errors=True)
    os.makedirs(bundle)
    for p in chosen:
        target = os.path.join(bundle, f"{p['name']}-{p['version']}.app")
        try:
            os.link(p["path"], target)
        except OSError:
            shutil.copyfile(p["path"], target)
    with open(os.path.join(bundle, "installed"), "w") as f:
        for p in sorted(chosen, key=lambda p: p["name"]):
            f.write(f"{p['name']}\t{p['version']}\t{p['digest']}\n")
    if text is not None:
        with open(os.path.join(bundle, "index"), "wb") as f:
            f.write(text)
    sources, missing = notice(url, [p for p in chosen if not p.get("local")], cache, arch)
    sources += local_notice([p for p in chosen if p.get("local")])
    with open(os.path.join(out, "sources.txt"), "w") as f:
        f.write(sources)
    total = 0
    print(f"preinstall: index serial {serial} from {url}, {len(chosen)} packages:" if text is not None else f"preinstall: {len(chosen)} packages from local repositories only:")
    for p in sorted(chosen, key=lambda p: p["name"]):
        kind = f"{len(p['tree']['files'])} files in /usr" if p["tree"] else "app in /Packages"
        print(f"  {p['name']:<20} {p['version']:<12} {p['size'] / (1 << 20):6.1f} MiB  {kind}{'  (local)' if p.get('local') else ''}")
        total += p["size"]
    print(f"preinstall: {total / (1 << 20):.1f} MiB in {bundle}")
    for m in missing:
        print(f"preinstall: warning: the repository has no source for {m} in pool/src")
    for m in mismatch:
        print(f"preinstall: warning: {m}")


def local_notice(chosen):
    if not chosen:
        return ""
    lines = [
        "",
        "Packages built locally for this card, not taken from the Bramble package repository:",
        "",
    ]
    for p in sorted(chosen, key=lambda p: p["name"]):
        lines.append(f"{p['name']} {p['version']}")
        sources = [path for path, _ in (p["tree"] or {}).get("files", []) if path.startswith("usr/compat/debian/usr/share/doc/bramble-compat/") and path.endswith(f"/{p['name']}.sources")]
        for path in sources:
            lines.append(f"    Debian binary and source packages, with versions: /{path}")
    if any(p["name"].startswith("debian-") for p in chosen):
        lines += ["", "The Debian source packages are fetched with make debian-sources, checked against Debian's Sources.xz."]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    main()
