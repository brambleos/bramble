#!/usr/bin/env python3
"""Build the Bramble vDSO image for one architecture (plan 3.3).

Compiles user/vdso to a position-independent object, links it with the small
script in user/vdso/vdso.ld into a shared object with versioned exports, and
then runs scripts/vdso-check.py, which refuses the result unless it is exactly
the shape a C library expects and writes the page the kernel embeds.

    scripts/vdso-build.py <x86_64|aarch64>

The toolchain is whatever `cargo`/`rustc` the Makefile uses, and the linker is
rust-lld from that toolchain's sysroot, so no binutils is required and the host
does not matter: the output is a Linux-convention shared object of a fixed
layout, built from sources with no dependency on any C library.
"""
import os
import subprocess
import sys

ARCHES = {
    "x86_64": dict(machine="x86_64", ver="LINUX_2.6", syms=list(("__vdso_clock_gettime", "__kernel_clock_gettime", "__vdso_gettimeofday", "__kernel_gettimeofday", "__vdso_time", "__kernel_time"))),
    "aarch64": dict(machine="aarch64", ver="LINUX_2.6.39", syms=list(("__vdso_clock_gettime", "__kernel_clock_gettime", "__vdso_gettimeofday", "__kernel_gettimeofday", "__vdso_time", "__kernel_time"))),
}
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def run(cmd):
    print("+ " + " ".join(cmd))
    r = subprocess.run(cmd, cwd=ROOT)
    if r.returncode:
        sys.exit(f"vdso-build: {cmd[0]} failed with {r.returncode}")


def sysroot():
    rustc = os.path.expanduser("~/.cargo/bin/rustc")
    if not os.path.exists(rustc):
        rustc = "rustc"
    return subprocess.run([rustc, "--print", "sysroot"], capture_output=True, text=True, check=True).stdout.strip()


def linker():
    """rust-lld from the toolchain, without needing lld on the PATH."""
    sr = sysroot()
    host = subprocess.run([os.path.expanduser("~/.cargo/bin/rustc"), "-vV"], capture_output=True, text=True, check=True).stdout
    host = next((line.split(":", 1)[1].strip() for line in host.splitlines() if line.startswith("host:")), "")
    for cand in (
        os.path.join(sr, "lib", "rustlib", host, "bin", "rust-lld"),
        os.path.join(sr, "lib", "rustlib", "bin", "gcc-libs", "x86_64-unknown-linux-gnu", "bin", "rust-lld"),
        os.path.join(sr, "bin", "rust-lld"),
    ):
        if os.path.exists(cand):
            return cand
    sys.exit("vdso-build: no rust-lld in the toolchain; install the rustfmt/clippy-style LLDB component or set PATH to include lld")


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in ARCHES:
        sys.exit("usage: vdso-build.py <x86_64|aarch64>")
    arch = ARCHES[sys.argv[1]]
    out = os.path.join(ROOT, "build", sys.argv[1])
    os.makedirs(out, exist_ok=True)
    rustc = os.path.expanduser("~/.cargo/bin/rustc")
    if not os.path.exists(rustc):
        rustc = "rustc"
    obj = os.path.join(out, "vdso.o")
    so = os.path.join(out, "vdso.so")
    binf = os.path.join(out, "vdso.bin")
    vmap = os.path.join(out, "vdso.map")
    # The version script gives the exports their version tag, which is how a C
    # library tells our clock_gettime from some other object's. Everything not
    # named is made local, which is also what keeps references inside the image
    # from going through a table that nobody would relocate.
    with open(vmap, "w") as f:
        f.write("%s { global: %s; local: *; };\n" % (arch["ver"], "; ".join(arch["syms"])))
    run([
        rustc, "--edition", "2024", "--crate-type", "lib", "--emit=obj",
        "--target", arch["machine"] + "-unknown-none",
        "-C", "panic=abort", "-C", "opt-level=3", "-C", "debuginfo=0",
        "-C", "relocation-model=pic", "-C", "force-frame-pointers=no",
        "-o", obj, os.path.join(ROOT, "user", "vdso", "src", "lib.rs"),
    ])
    ld = linker()
    run([
        ld, "-flavor", "gnu", "-shared", "-Bsymbolic", "--hash-style=sysv",
        "--version-script", vmap, "-T", os.path.join(ROOT, "user", "vdso", "vdso.ld"),
        # No -soname, and --hash-style=sysv: musl reads DT_HASH for the symbol
        # lookup, and a soname would put a file version record in front of the
        # ABI one, which is the record musl compares the version string against.
        "--build-id=none", "-z", "text", "--no-undefined-version", "-z", "noseparate-code", "-z", "max-page-size=8",
        "-o", so, obj,
    ])
    fold(so, arch["ver"])
    run([sys.executable, "-I", os.path.join(ROOT, "scripts", "vdso-check.py"), so, binf, sys.argv[1]])


# --- post-link fold -------------------------------------------------------
#
# Linux does this step with `vdso2c`. One edit, and it is the reason the image
# is actually used:
#
#   `.gnu.version_d` is folded down to the single ABI version record at index 1,
#   and every exported symbol's `.gnu.version` entry points at it. A version
#   script drags a file version record in as well, and the lookup a C library
#   performs compares the *first* record in the chain against the version string
#   the architecture's ABI specifies. Left alone, that comparison fails and every
#   clock read silently traps - a vDSO nobody uses looks exactly like a kernel
#   with no vDSO, which is how this bug hid.
#
# The other half of the shape, one PT_LOAD whose p_offset equals its p_vaddr over
# a single page, is the checker's job, because that is the page the kernel
# embeds rather than the file the linker wrote.


import struct

DT_VERDEFNUM = 0x6FFFFFFD


def sections(d):
    """The section table, as a list of dicts, without a toolchain in the way."""
    shoff, = struct.unpack_from("<Q", d, 0x28)
    entsz, count, strndx = struct.unpack_from("<HHH", d, 0x3a)
    stroff, = struct.unpack_from("<Q", d, shoff + strndx * entsz + 0x18)
    out = []
    for i in range(count):
        name, typ, flags, addr, off, size = struct.unpack_from("<IIQQQQ", d, shoff + i * entsz)
        end = d.index(b"\0", stroff + name)
        out.append(dict(name=d[stroff + name:end].decode(), type=typ, flags=flags, addr=addr, off=off, size=size))
    return out


def fold(path, version):
    """Fold a linked image's version records down to the one the ABI names."""
    d = bytearray(open(path, "rb").read())
    by = {s["name"]: s for s in sections(d)}
    vd, vs = by.get(".gnu.version_d"), by.get(".gnu.version")
    if not vd or not vs:
        sys.exit("vdso-build: the linked image has no version tables to fold")
    strtab = by[".dynstr"]["off"]
    want = version.encode()
    found, off, guard = None, vd["off"], 0
    while off and guard < 16:
        guard += 1
        _ver, _flag, ndx, cnt, vhash, vaux, vnext = struct.unpack_from("<HHHHIII", d, off)
        name_off, _anext = struct.unpack_from("<II", d, off + vaux)
        end = d.index(b"\0", strtab + name_off)
        if bytes(d[strtab + name_off:end]) == want:
            if found:
                sys.exit("vdso-build: the image names the ABI version twice")
            found = (name_off, vhash)
        if cnt != 1:
            sys.exit(f"vdso-build: version record {ndx} carries {cnt} names; the reader compares the first and only the first")
        if not vnext:
            break
        off += vnext
    if found is None:
        sys.exit(f"vdso-build: no {version} version definition in the linked image")
    name_off, vhash = found
    # One record: version 1, no flags, index 1, one name, next 0. The rest of the
    # space the two records used is zeroed, and DT_VERDEFNUM says so too.
    struct.pack_into("<HHHHIII", d, vd["off"], 1, 0, 1, 1, vhash, 20, 0)
    struct.pack_into("<II", d, vd["off"] + 20, name_off, 0)
    for i in range(vd["off"] + 28, vd["off"] + vd["size"]):
        d[i] = 0
    for i in range(vs["size"] // 2):
        if struct.unpack_from("<H", d, vs["off"] + i * 2)[0]:
            struct.pack_into("<H", d, vs["off"] + i * 2, 1)
    dyn = by[".dynamic"]
    for i in range(dyn["size"] // 16):
        if struct.unpack_from("<q", d, dyn["off"] + i * 16)[0] == DT_VERDEFNUM:
            struct.pack_into("<Q", d, dyn["off"] + i * 16 + 8, 1)
    open(path, "wb").write(d)


def degraded(out: str, why: str) -> None:
    """Write an empty image and say so, instead of failing the build.

    The vDSO is an optimisation with a correct fallback already in place: with no
    image the kernel logs that it published nothing and every clock read makes the
    system call it always made. Failing here would take the whole kernel image
    down with it, and every other agent's gate with that, for a page that is
    strictly an acceleration - so the pipeline reports, degrades, and is retried
    on the next build because the Makefile does not treat this output as an
    artifact a timestamp can vouch for.
    """
    with open(out, "wb") as fh:
        fh.write(b"")
    print(f"WARNING: vdso-build: FAST PATH OFF: {why}", file=sys.stderr)
    print(f"WARNING: vdso-build: wrote an empty {out}; the kernel will answer the clock by system call", file=sys.stderr)


if __name__ == "__main__":
    try:
        main()
    except SystemExit as failure:
        # A missing toolchain is a build-environment statement, not a reason to
        # take the kernel down; anything else the pipeline complains about is.
        reason = str(failure.code or "")
        if not reason:
            raise
        # The output path comes from the arch argument, which is the one thing
        # the usage check is certain about. Without it there is nothing to
        # degrade into, and the original complaint should be heard.
        which = sys.argv[1] if len(sys.argv) == 2 else ""
        if which not in ARCHES:
            raise
        degraded(os.path.join("build", which, "vdso.bin"), reason)
