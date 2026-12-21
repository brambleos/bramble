#!/usr/bin/env python3
"""Make the caches of a Debian amd64 tree inside a Bramble guest.

The amd64 trees are built without a chroot, so the files Debian's package
scripts would generate are missing: ld.so.cache, glib schemas, pixbuf loaders,
icon and font caches, the MIME database. This boots the Wyse kernel in QEMU
with the tree, runs the tree's own tools once, and unpacks what they wrote
into the tree on the host. The result stays in the tree, so every later cpio
and package has it.

The trees are packed from the same .debs, so the work happens once, in the
largest one, and its output is then copied into the others. Each cache goes to
the tree that ships the package writing it, so debian-base carries the loader
and iconv caches, debian-gtk the GTK ones, and debian-firefox only what
neither of them has. Run it again and it does nothing.

usage: debroot-caches.py [--force] TREE [TREE ...]   (small to large)
"""
import base64, io, os, re, shutil, subprocess, sys, tarfile, tempfile, types

HERE = os.path.dirname(os.path.abspath(__file__))
src = open(os.path.join(HERE, "glibc-test.py")).read().replace("sys.exit(main())", "")
gt = types.ModuleType("gt")
gt.__file__ = os.path.join(HERE, "glibc-test.py")
exec(compile(src, gt.__file__, "exec"), gt.__dict__)

D = "/usr/compat/debian"
MA = "x86_64-linux-gnu"
STEPS = [
    ("iconvconfig", f"{D}/usr/sbin/iconvconfig"),
    ("glib schemas", f"{D}/usr/lib/{MA}/glib-2.0/glib-compile-schemas /usr/share/glib-2.0/schemas"),
    ("pixbuf loaders", f"{D}/usr/lib/{MA}/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders --update-cache"),
    ("gtk input modules", f"{D}/usr/lib/{MA}/libgtk-3-0t64/gtk-query-immodules-3.0 --update-cache"),
    ("mime database", f"PKGSYSTEM_ENABLE_FSYNC=0 {D}/usr/bin/update-mime-database /usr/share/mime"),
    ("icon cache hicolor", f"{D}/usr/bin/gtk-update-icon-cache -q -f -t /usr/share/icons/hicolor"),
    ("icon cache Adwaita", f"{D}/usr/bin/gtk-update-icon-cache -q -f -t /usr/share/icons/Adwaita"),
    ("font cache", f"{D}/usr/bin/fc-cache -s -f"),
    ("ld.so.cache", f"{D}/usr/sbin/ldconfig"),
]
# What the steps leave behind, relative to the compat root.
KEEP = ["etc/ld.so.cache", "usr/lib/%s/gdk-pixbuf-2.0/2.10.0/loaders.cache" % MA, "usr/share/glib-2.0/schemas/gschemas.compiled",
        "usr/lib/%s/gtk-3.0/3.0.0/immodules.cache" % MA, "usr/lib/%s/gconv/gconv-modules.cache" % MA, "var/cache/fontconfig",
        "usr/share/icons/hicolor/icon-theme.cache", "usr/share/icons/Adwaita/icon-theme.cache"]
MIME = "usr/share/mime"
# A cache belongs to the Debian package whose postinst writes it, which is what
# decides which of our packages ships it: a tree copies a cache only if the tree
# has that package.
OWNER = {"etc/ld.so.cache": "libc-bin", "usr/lib/%s/gconv/gconv-modules.cache" % MA: "libc-bin",
         "usr/lib/%s/gdk-pixbuf-2.0/2.10.0/loaders.cache" % MA: "libgdk-pixbuf-2.0-0",
         "usr/lib/%s/gtk-3.0/3.0.0/immodules.cache" % MA: "libgtk-3-0t64",
         "usr/share/glib-2.0/schemas/gschemas.compiled": "libglib2.0-0t64",
         "usr/share/icons/hicolor/icon-theme.cache": "hicolor-icon-theme",
         "usr/share/icons/Adwaita/icon-theme.cache": "adwaita-icon-theme",
         "var/cache/fontconfig": "fontconfig", MIME: "shared-mime-info"}


def owner(rel):
    return OWNER[MIME] if rel.startswith(MIME + "/") else OWNER.get(rel, "")


def has(tree, pkg):
    return pkg and os.path.exists(os.path.join(tree, "var/lib/dpkg/info", f"{pkg}.list"))


def make(tree):
    """Boot the tree and run its own cache tools in a guest."""
    work = tempfile.mkdtemp(prefix="bramble-caches-")
    cpio, stick = os.path.join(work, "c.cpio"), os.path.join(work, "stick.img")
    os.makedirs(os.path.join(work, "t", "usr"))
    gt.make_cpio("wyse", cpio, tree, os.path.join(work, "t"), "build/x86_64/ports/usr", "none")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkstick.py"), stick, "--size-mib", "1536",
                    "EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi",
                    "bramble-wyse.img=build/wyse/bramble-wyse.img", f"bramble-firmware.cpio={cpio}"], check=True)
    os.remove(cpio)
    shutil.copy("/opt/homebrew/share/qemu/edk2-i386-vars.fd", os.path.join(work, "vars.fd"))
    q = ["qemu-system-x86_64", "-machine", "q35", "-cpu", "max", "-m", "3G", "-smp", "4", "-display", "none", "-serial", "stdio", "-no-reboot",
         "-drive", "if=pflash,format=raw,readonly=on,file=/opt/homebrew/share/qemu/edk2-x86_64-code.fd",
         "-drive", f"if=pflash,format=raw,file={work}/vars.fd", "-device", "qemu-xhci",
         "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}", "-device", "usb-storage,drive=stick,bootindex=0"]
    g = gt.Guest(q)
    log = []
    try:
        why = g.login()
        if why:
            sys.exit(why)
        for name, cmd in STEPS:
            ok, text = g.run(f"zsh -c '{cmd} 2>&1; echo step-rc=$?'", 600)
            rc = re.search(r"step-rc=(\d+)", text.split("\n", 1)[-1] if "\n" in text else text)
            log.append(f"{name}: {'rc ' + rc.group(1) if rc else 'no answer'}")
            if rc and rc.group(1) != "0":
                log[-1] += " (" + " | ".join(text.strip().splitlines()[-3:]) + ")"
            print("\ncaches:", log[-1], flush=True)
        names = " ".join(KEEP)
        # The MIME database: its top-level files only (the per-type XML copies are not read).
        pack = f"cd {D} && {D}/usr/bin/tar -cf - {names} $({D}/usr/bin/find {MIME} -maxdepth 1 -type f) 2>/dev/null | {D}/usr/bin/gzip -9 | {D}/usr/bin/base64 -w 0"
        ok, text = g.run(f"zsh -c '{pack}; echo; echo PACK-END'", 900)
        m = re.search(r"\n([A-Za-z0-9+/=]{200,})\n", text)
        if not m:
            sys.exit("caches: no archive came back")
        data = base64.b64decode(m.group(1))
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as t:
            names = t.getnames()
            for member in t.getmembers():
                member.mode = 0o644 if member.isfile() else 0o755
            t.extractall(tree, filter="data")
        for l in log:
            print("caches:", l)
        print(f"caches: {len(names)} entries unpacked into {tree}")
        g.run("poweroff", 30)
    finally:
        g.close()
        shutil.rmtree(work, ignore_errors=True)
    return names


def harvest(tree):
    """The cache files the guest step above leaves in a tree, as paths under it."""
    out = [p for p in KEEP if os.path.exists(os.path.join(tree, p))]
    if os.path.isdir(os.path.join(tree, MIME)):
        out += [os.path.join(MIME, f) for f in sorted(os.listdir(os.path.join(tree, MIME)))
                if os.path.isfile(os.path.join(tree, MIME, f))]
    return out


def sync(tree, others):
    """Copy the caches of one tree into the others, each into the tree that ships it."""
    got = harvest(tree)
    for other in others:
        if other == tree:
            continue
        n = 0
        for rel in got:
            if not has(other, owner(rel)):
                continue
            src, dst = os.path.join(tree, rel), os.path.join(other, rel)
            if os.path.isdir(src):
                shutil.copytree(src, dst, dirs_exist_ok=True)
            else:
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copy2(src, dst)
            n += 1
        print(f"caches: {n} entries copied into {other}")


# What the steps above leave behind is what a tree must have. ld.so.cache is
# asked for and not expected: the Debian ldconfig is static-pie, which our loader
# does not run, and the loader reads the default directories without a cache.
OPTIONAL = ["etc/ld.so.cache"]
TOOLS = "usr/bin/fc-cache"                              # the tree that has this can make them all


def needed(tree):
    """The caches this tree ships and does not have."""
    out = []
    for rel in KEEP + [MIME]:
        if rel in OPTIONAL or not has(tree, owner(rel)):
            continue
        want = os.path.join(tree, MIME, "mime.cache") if rel == MIME else os.path.join(tree, rel)
        if not os.path.exists(want):
            out.append(rel)
    return out


def main():
    args = sys.argv[1:]
    force = args and args[0] == "--force"
    trees = [os.path.abspath(p) for p in (args[1:] if force else args)]
    gone = [t for t in trees if not os.path.isdir(t)]
    trees = [t for t in trees if os.path.isdir(t)]
    if not trees:
        sys.exit(__doc__)
    need = [t for t in trees if force or needed(t)]
    if not need:
        print("caches: the trees have them already")
        return
    # The work is done once, in the last tree that can do it (the caller lists them
    # small to large, so that is the one with the most packages), and the result is
    # then copied down. A tree that already has caches only lends them.
    maker = next((t for t in reversed(trees) if os.path.exists(os.path.join(t, TOOLS))), None)
    if maker is None:
        sys.exit(f"caches: none of {trees} has {TOOLS}")
    if needed(maker):
        make(maker)
    sync(maker, need)
    left = [t for t in need if needed(t)]
    if left:
        sys.exit(f"caches: still missing in {' '.join(left)}")
    if gone:
        print(f"caches: skipped trees that are not there yet: {' '.join(gone)}")


main()
