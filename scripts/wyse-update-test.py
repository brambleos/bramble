#!/usr/bin/env python3
"""The Wyse 5070 update scheme, tested end to end on the USB stick and on an
installed disk, one QEMU run at a time.

Usage:
  python3 -I scripts/wyse-update-test.py \
      --stick STICK.img --efi LOADER.efi \
      --kernel KERN.img --cpio FIRM.cpio \
      --version 0.155.0 --old-version 0.153.0 --serial 2 \
      [--disk-mib 8192] [--only good-stick,good-disk,broken,bad-sig,full]

The stick is the factory stick the build makes: the current loader and the
version it starts from. The kernel and cpio are the update's payload. The
installed disk image is built in the work folder from the same layout (one
GPT, one FAT32 volume, the same files, a bigger volume) and the same
scenarios run against it.

Scenarios, each ending in a PASS or FAIL line:
  good-stick   the update installs, the trial starts, commits after a healthy
               start, and the next boot takes it as the good set.
  good-disk    the same, on the installed disk.
  broken       the update's kernel cannot start; the trial dies, the next
               boot goes back to the previous system by itself, and the
               version is not tried a second time.
  bad-sig      an update signed with a key the machine does not know is
               refused, and nothing on the volume is changed.
  full         a volume with too little room is refused before anything is
               written to it.

Every QEMU run goes through wyse-powercut.py (bounded, one guest at a time,
killed by its own process number); the volume is read back from the image
with fatls.py after each stop.
"""
import argparse
import difflib
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
TOOLS = os.environ.get("TOOLS", os.path.expanduser("~/wyse-tasks/tools"))
FATLS = os.path.join(TOOLS, "fatls.py")
DRIVER = os.path.join(HERE, "wyse-powercut.py")
MKSTICK = os.path.join(HERE, "mkstick.py")
WYSE_REPO = os.path.join(HERE, "wyse-repo.py")
PKG_REPO = os.path.join(HERE, "pkgrepo.py")
WORK = None


def fail(msg):
    print(f"FAIL {msg}")
    return False


def ok(msg):
    print(f"PASS {msg}")
    return True


def run(cmd, timeout=600):
    out = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if out.returncode != 0:
        raise RuntimeError(f"{' '.join(cmd[:4])}... failed:\n{out.stdout[-2000:]}\n{out.stderr[-2000:]}")
    return out.stdout


def public_key(keyfile):
    spec = importlib.util.spec_from_file_location("pkgrepo", PKG_REPO)
    ed = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ed)
    secret = bytes.fromhex(open(keyfile).read().strip())
    return ed.public_key(secret).hex()


def build_repo(name, kernel, cpio, version, serial):
    """Build a signed repository in the work folder; returns (dir, pubkey)."""
    out = os.path.join(WORK, name)
    key = os.path.join(WORK, f"{name}.key")
    run([sys.executable, "-I", WYSE_REPO, "build", "--out", out, "--version", version,
         "--serial", str(serial), "--kernel", kernel, "--cpio", cpio, "--key", key],
        timeout=300)
    return out, public_key(key)


def serve(name, out):
    """Start the repository server on an ephemeral port; return (proc, port)."""
    key = os.path.join(WORK, f"{name}.key")
    log = open(os.path.join(WORK, f"{name}-serve.log"), "wb")
    p = subprocess.Popen([sys.executable, "-I", WYSE_REPO, "serve",
                          "--out", out, "--key", key, "--port", "0"],
                         stdout=log, stderr=subprocess.STDOUT)
    deadline = time.time() + 15
    while time.time() < deadline:
        if p.poll() is not None:
            log.close()
            raise RuntimeError(f"the repository server {name} died at startup:\n"
                               f"{open(log.name, 'rb').read().decode('utf-8', 'replace')[-1500:]}")
        if os.path.exists(log.name) and b"PORT " in open(log.name, "rb").read():
            text = open(log.name).read()
            for line in text.splitlines():
                if line.startswith("PORT "):
                    return p, int(line.split()[1])
        time.sleep(0.2)
    p.terminate()
    raise RuntimeError(f"the repository server {name} did not start in time")


def qemu(stick, with_nic, runs, maxs, expects=()):
    """One bounded QEMU run through the power-cut driver."""
    cmd = [sys.executable, "-I", DRIVER, stick]
    if not with_nic:
        cmd.append("--no-nic")
    cmd += ["--max", str(maxs)]
    for r in runs:
        cmd += ["--run", r]
    for e in expects:
        cmd += ["--expect", e]
    # The driver runs in its own session; the emulator runs in a second
    # session under it. A slow run is stopped by killing the driver's group
    # with SIGTERM (its handler kills the emulator group) and, if it
    # survives, by force. A hard kill first would orphan the emulator and
    # leave the image locked for the next run.
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         text=True, start_new_session=True)
    text = ""
    try:
        text = p.communicate(timeout=maxs + 240)
        text = text[0] + text[1]
    except subprocess.TimeoutExpired:
        import signal as _signal, os as _os
        try:
            _os.killpg(_os.getpgid(p.pid), _signal.SIGTERM)
        except (ProcessLookupError, OSError):
            p.terminate()
        try:
            text = p.communicate(timeout=15)[0] + (p.communicate(timeout=5)[1] or "")
        except subprocess.TimeoutExpired:
            try:
                _os.killpg(_os.getpgid(p.pid), _signal.SIGKILL)
            except (ProcessLookupError, OSError):
                p.kill()
            text = p.communicate()[0] + p.communicate()[1]
    text = text or ""
    versions = []
    work = None
    for line in text.splitlines():
        s = line.strip()
        # The driver prints one line per start: the last version its kernel
        # banner showed, or "none".
        if s.startswith("=== booted versions seen"):
            v = s.split(":", 1)[1].strip()
            versions = [] if v == "none" else [v]
        if line.strip().startswith("work folder:"):
            work = line.split("work folder:", 1)[1].strip()
    # The serial stream lives in the driver's console file, not on stdout.
    if work and os.path.exists(os.path.join(work, "console.txt")):
        text += "\n" + open(os.path.join(work, "console.txt"), "rb").read().decode("utf-8", "replace")
    return versions, text


def voltext(stick):
    rec = state = listing = ""
    for name, target in (("bramble-boot.txt", "rec"), ("bramble-update.txt", "state")):
        out = subprocess.run([sys.executable, "-I", FATLS, stick, "--get", name],
                             capture_output=True, text=True)
        if out.returncode == 0:
            if target == "rec":
                rec = out.stdout
            else:
                state = out.stdout
    out = subprocess.run([sys.executable, "-I", FATLS, stick], capture_output=True, text=True)
    if out.returncode == 0:
        # Directory lines are noise here: the kernel logs to BOOT.LOG and
        # `pkg repo` stores its configuration in PACKAGES/.repo, and either
        # one grows the parent directory's size line. The first boot also
        # provisions the on-disk layout (the bramble/ tree) and creates
        # bramble/SYSTEM.BFS, whose size depends on the volume; that is base
        # behaviour, not an update artefact. Compare the regular files
        # only; a staging file the engine wrote would be one.
        lines = [l for l in out.stdout.splitlines()
                 if "BOOT.LOG" not in l and "GPU.TXT" not in l and ".repo" not in l and "SYSTEM.BFS" not in l
                 and not l.rstrip().endswith("/")]
        listing = "\n".join(lines)
    return rec, state, listing


def build_image(path, size_mib, files, extra=()):
    """One GPT, one FAT32 volume, the given file set; the stick and the
    installed disk are built the same way."""
    run([sys.executable, "-I", MKSTICK, path, "--size-mib", str(size_mib)] + list(files) + list(extra))
    return path


def stick_files(stick):
    """The file set the stick starts with: the loader, the kernel and the
    firmware archive, read back from the image."""
    out = {}
    for name, key in (("EFI/BOOT/BOOTX64.EFI", "efi"),
                      ("bramble-wyse.img", "kernel"),
                      ("bramble-firmware.cpio", "cpio")):
        r = subprocess.run([sys.executable, "-I", FATLS, stick, "--get", name],
                           capture_output=True)
        if r.returncode != 0:
            raise RuntimeError(f"cannot read {name} from the stick:\n{r.stderr.decode('utf-8', 'replace')[:500]}")
        p = os.path.join(WORK, f"stick-{key}")
        open(p, "wb").write(r.stdout)
        out[key] = p
    return out


def scenario_good(img, args, version, url, pub, label):
    """Install, arm, trial, commit; the next boot takes the new good set."""
    r1, t1 = qemu(img, True, [f"pkg repo {url} {pub}", "softwareupdate -i"], 300, ["is ready"])
    if "is ready" not in t1:
        return fail(f"{label}: the update did not report ready; the end of its output:\n{t1[-1200:]}")
    r2, t2 = qemu(img, True, ["softwareupdate --restart"], 120, ["Restarting to try"])
    if "Restarting to try" not in t2:
        return fail(f"{label}: the update did not arm")
    # Wait for the commit itself, not the trial-start message: the commit
    # lands twenty seconds after the trial start, and the driver stops the
    # run as soon as every expectation has been seen.
    r3, t3 = qemu(img, False, [], 45, ["is now the system"])
    if "is now the system" not in t3:
        return fail(f"{label}: the trial did not commit after a healthy start")
    r4, t4 = qemu(img, False, [], 45)
    if version not in r4:
        return fail(f"{label}: the next boot did not take the new good set: {r4}")
    _, state, _ = voltext(img)
    if "phase committed" not in state:
        return fail(f"{label}: the state file does not record the commit")
    return ok(f"{label}: {version} installed, committed after a healthy start, and now the good set")


def scenario_broken(img, args, url, pub, label):
    """The trial dies; the next boot goes back by itself and never retries."""
    r1, t1 = qemu(img, True, [f"pkg repo {url} {pub}", "softwareupdate -i"], 300, ["is ready"])
    if "is ready" not in t1:
        return fail(f"{label}: the update did not report ready")
    r2, t2 = qemu(img, True, ["softwareupdate --restart"], 120, ["Restarting to try"])
    if "Restarting to try" not in t2:
        return fail(f"{label}: the update did not arm")
    qemu(img, False, [], 30)  # the trial dies on the jump; the run is cut at its bound
    r4, t4 = qemu(img, False, [], 45)
    if args.old_version not in r4:
        return fail(f"{label}: the boot after the dead trial did not come back: {r4}")
    r5, t5 = qemu(img, False, [], 45)
    if args.old_version not in r5:
        return fail(f"{label}: the system is not back on the previous version: {r5}")
    if "went back to" not in t4 + t5:
        return fail(f"{label}: no fallback line on the console")
    _, state, _ = voltext(img)
    if "phase failed" not in state:
        return fail(f"{label}: the state file does not record the failure")
    return ok(f"{label}: the dead trial went back to {args.old_version} by itself")


def changes(before, after):
    """What differs between two readings of the volume, line by line."""
    old, new = ("\n".join(str(p) for p in v).splitlines() for v in (before, after))
    return "\n".join(list(difflib.unified_diff(old, new, "before", "after", lineterm="", n=0))[:40])


def scenario_bad_sig(img, args, url, pub, label):
    """The index is signed with a foreign key; nothing is written."""
    # The first start of a fresh stick puts the bundled packages on it; that is the
    # stick setting itself up, not the update, so the reading starts after it.
    qemu(img, True, [], 120)
    before = voltext(img)
    _, t1 = qemu(img, True, [f"pkg repo {url} {pub}", "softwareupdate -i"], 240)
    after = voltext(img)
    if after != before:
        return fail(f"{label}: the refused update left the volume changed:\n{changes(before, after)}")
    if "signature" not in t1.lower():
        return fail(f"{label}: the refusal was not printed: {t1[-500:]}")
    return ok(f"{label}: the foreign signature was refused and nothing was changed")


def scenario_full(img, args, url, pub, label):
    """The volume is full; the refusal comes before anything is written."""
    before = voltext(img)
    _, t1 = qemu(img, True, [f"pkg repo {url} {pub}", "softwareupdate -i"], 240)
    after = voltext(img)
    if after != before:
        return fail(f"{label}: the full volume was changed anyway:\n{changes(before, after)}")
    if "free but the update needs" not in t1:
        return fail(f"{label}: the full-disk refusal was not printed: {t1[-500:]}")
    return ok(f"{label}: the full disk was refused before anything was written")


def main():
    global WORK
    ap = argparse.ArgumentParser()
    ap.add_argument("--stick", required=True, help="the factory stick image")
    ap.add_argument("--efi", required=True, help="the UEFI loader the stick carries")
    ap.add_argument("--kernel", required=True, help="the update's bramble-wyse.img")
    ap.add_argument("--cpio", required=True, help="the update's bramble-firmware.cpio")
    ap.add_argument("--version", required=True, help="the update's version")
    ap.add_argument("--old-version", required=True, help="the version the stick starts from")
    ap.add_argument("--serial", type=int, required=True)
    ap.add_argument("--disk-mib", type=int, default=8192)
    ap.add_argument("--only", default="", help="comma list of scenarios")
    ap.add_argument("--keep", action="store_true", help="leave the work folder")
    args = ap.parse_args()
    WORK = tempfile.mkdtemp(prefix="wyse-update-test-")

    # The disk and the full volume start from the same files as the stick
    # (the old version); only the repositories carry the update.
    sfiles = stick_files(args.stick)

    # The update's cpio carries the bramble-release marker; without it the
    # trial kernel cannot tell it is the version being tried and the scheme
    # would fall back even after a healthy start.
    marked = os.path.join(WORK, "payload-cpio-marked.cpio")
    run([sys.executable, "-I", WYSE_REPO, "mark", "--cpio", args.cpio, "--out", marked,
         "--board", "wyse", "--version", args.version], timeout=120)

    # The repositories.
    good, pubg = build_repo("repo-good", args.kernel, marked, args.version, args.serial)
    broken_k = os.path.join(WORK, "broken-kernel.img")
    shutil.copy(args.kernel, broken_k)
    with open(broken_k, "r+b") as f:
        f.seek(24)
        f.write(b"\x01" + b"\x00" * 7)  # the ELF entry point to 1; the headers stay valid
    broken, pubb = build_repo("repo-broken", broken_k, marked, args.version, args.serial + 1)
    badsig, pubx = build_repo("repo-badsig", args.kernel, marked, args.version, args.serial)

    servers = {}
    for name, repo in (("repo-good", good), ("repo-broken", broken), ("repo-badsig", badsig)):
        servers[name] = serve(name, repo)
    urlg = f"http://10.0.2.2:{servers['repo-good'][1]}/"
    urlb = f"http://10.0.2.2:{servers['repo-broken'][1]}/"
    urlx = f"http://10.0.2.2:{servers['repo-badsig'][1]}/"

    # Working copies: one stick per scenario that touches it, one disk.
    stick_names = ("good-stick", "broken", "bad-sig")
    imgs = {}
    for n in stick_names:
        p = os.path.join(WORK, f"stick-{n}.img")
        shutil.copy(args.stick, p)
        imgs[n] = p
    # The full volume: the factory file set (about 28 MB) plus enough junk
    # that the update (about 28 MB plus the spare) does not fit; the
    # refusal must come before anything is written.
    full = os.path.join(WORK, "stick-full.img")
    junk = os.path.join(WORK, "junk.bin")
    with open(junk, "wb") as f:
        f.seek(462 * 1024 * 1024 - 1)
        f.write(b"\0")
    build_image(full, 512, [
        f"EFI/BOOT/BOOTX64.EFI={sfiles['efi']}",
        f"bramble-wyse.img={sfiles['kernel']}",
        f"bramble-firmware.cpio={sfiles['cpio']}",
    ], extra=["junk.bin=" + junk])
    imgs["full"] = full
    disk = os.path.join(WORK, "disk-good.img")
    build_image(disk, args.disk_mib, [
        f"EFI/BOOT/BOOTX64.EFI={sfiles['efi']}",
        f"bramble-wyse.img={sfiles['kernel']}",
        f"bramble-firmware.cpio={sfiles['cpio']}",
    ])
    imgs["good-disk"] = disk

    chosen = set(args.only.split(",")) if args.only else {"good-stick", "good-disk", "broken", "bad-sig", "full"}
    results = []
    if "good-stick" in chosen:
        results.append(scenario_good(imgs["good-stick"], args, args.version, urlg, pubg, "good-stick"))
    if "good-disk" in chosen:
        results.append(scenario_good(imgs["good-disk"], args, args.version, urlg, pubg, "good-disk"))
    if "broken" in chosen:
        results.append(scenario_broken(imgs["broken"], args, urlb, pubb, "broken"))
    if "bad-sig" in chosen:
        # The machine knows pubg; the repository is signed with the badsig key.
        results.append(scenario_bad_sig(imgs["bad-sig"], args, urlx, pubg, "bad-sig"))
    if "full" in chosen:
        results.append(scenario_full(imgs["full"], args, urlg, pubg, "full"))

    for s in servers.values():
        s[0].terminate()
    if not args.keep:
        shutil.rmtree(WORK, ignore_errors=True)
    else:
        print(f"work folder: {WORK}")
    if all(results):
        print("all scenarios passed")
        return 0
    print(f"{sum(1 for r in results if not r)} scenario(s) failed")
    return 1


if __name__ == "__main__":
    sys.exit(main())
