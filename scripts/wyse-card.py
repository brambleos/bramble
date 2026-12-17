#!/usr/bin/env python3
# Sort the everyday programs (make BOARD=wyse card-apps) into the three places of the Wyse stick.
#
#   python3 -I scripts/wyse-card.py CARD_APPS STICK --apps "NAME ..." --packages "NAME ..."
#
# STICK/apps              The small desktop programs and the SSH server. They go into
#                         bramble-firmware.cpio, which the loader reads into memory at every
#                         start, so only what Launchpad or a daemon must find at once is here.
# STICK/usr-root/usr/bin  Every other program: the command-line tools. They are part of the
#                         wyse-usr package, which is read in place from the disk: no start-up
#                         time and no memory until one runs. The file keeps the app format, so a
#                         tool has the permissions it was packed with and not those of a bare ELF.
# STICK/usr-bundle/preinstall
#                         The large desktop programs (Player, Preview), as packages. The first
#                         start copies them to the disk once.
#
# The list of bundled packages (preinstall/installed) is written here; the Makefile adds the
# line of wyse-usr, which it packs after this ran.

import argparse
import hashlib
import os
import re
import shutil
import sys


def version_of(app):
    """The version key of a packed program's manifest."""
    data = open(app, "rb").read(65536)
    m = re.search(rb"(?m)^version\s*=\s*([0-9.]+)\s*$", data)
    if not m:
        sys.exit(f"wyse-card: {app} has no version in its manifest")
    return m[1].decode()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("card_apps")
    p.add_argument("stick")
    p.add_argument("--apps", default="")
    p.add_argument("--packages", default="")
    a = p.parse_args()
    apps, packages = a.apps.split(), a.packages.split()
    here = {f[:-4] for f in os.listdir(a.card_apps) if f.endswith(".app")}
    missing = [n for n in apps + packages if n not in here]
    if missing:
        sys.exit(f"wyse-card: {a.card_apps} has no {', '.join(missing)}; run make BOARD=wyse card-apps")
    out = os.path.join(a.stick, "apps")
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    tools = os.path.join(a.stick, "usr-root", "usr", "bin")
    bundle = os.path.join(a.stick, "usr-bundle", "preinstall")
    os.makedirs(tools, exist_ok=True)
    os.makedirs(bundle, exist_ok=True)
    lines, sizes = [], {"start": 0, "disk": 0, "packages": 0}
    for name in sorted(here):
        src = os.path.join(a.card_apps, name + ".app")
        size = os.path.getsize(src)
        if name in packages:
            version = version_of(src)
            shutil.copyfile(src, os.path.join(bundle, f"{name}-{version}.app"))
            digest = hashlib.sha512(open(src, "rb").read()).hexdigest()
            lines.append(f"{name}\t{version}\t{digest}\n")
            sizes["packages"] += size
        elif name in apps:
            shutil.copyfile(src, os.path.join(out, name + ".app"))
            sizes["start"] += size
        else:
            to = os.path.join(tools, name)
            if os.path.lexists(to):
                sys.exit(f"wyse-card: /usr/bin/{name} is there already")
            shutil.copyfile(src, to)
            os.chmod(to, 0o755)
            sizes["disk"] += size
    with open(os.path.join(bundle, "installed"), "w") as f:
        f.writelines(lines)
    print(f"wyse-card: {sizes['start'] / 1e6:.1f} MB read at every start, {sizes['disk'] / 1e6:.1f} MB of tools used in place, {sizes['packages'] / 1e6:.1f} MB installed once")


main()
