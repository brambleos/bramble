#!/usr/bin/env python3
"""Boot the UEFI loader and the stub kernel in QEMU (q35 + OVMF).

Builds uefi/ (BOOTX64.EFI) and uefi/stub/ (the stub kernel), lays out a FAT
folder shaped like a real boot stick, and boots it from a USB mass storage
device the way the Wyse 5070 would. Pass when every stub line appears in order
and the stub exits QEMU through isa-debug-exit (status 33).

Run with: python3 -I scripts/uefi-test.py
"""

import os
import shutil
import struct
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UEFI = os.path.join(ROOT, "uefi")
STUB = os.path.join(UEFI, "stub")
CARGO = os.path.expanduser("~/.cargo/bin/cargo")
QEMU = "/opt/homebrew/bin/qemu-system-x86_64"
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"
TIMEOUT = 90
EXIT_OK = 33

LOADER = os.path.join(UEFI, "target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi")
KERNEL = os.path.join(STUB, "target/uefi-stub/x86_64-unknown-none/release/bramble-uefi-stub")

# The stub's serial lines, in the order it prints them.
EXPECTED = [
    "stub: bootinfo v1 ok",
    "stub: screen ",
    "stub: memory map ",
    "stub: rsdp 0x",
    "stub: firmware ",
    "stub: boot partition kind ",
    "stub: ready",
]


def run(cmd, cwd):
    print("+", " ".join(cmd))
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if r.returncode != 0:
        sys.stdout.write(r.stdout)
        sys.stderr.write(r.stderr)
        sys.exit("build failed: %s" % " ".join(cmd))
    return r


def newc_cpio(entries):
    """A newc (070701) archive from (name, mode, bytes) entries."""
    out = bytearray()
    ino = 1
    for name, mode, data in entries:
        namez = name.encode() + b"\0"
        hdr = b"070701"
        hdr += b"%08X" % ino  # inode
        hdr += b"%08X" % mode  # mode
        hdr += b"%08X" % 0  # uid
        hdr += b"%08X" % 0  # gid
        hdr += b"%08X" % 1  # nlink
        hdr += b"%08X" % 0  # mtime
        hdr += b"%08X" % len(data)  # filesize
        hdr += b"%08X" % 0  # devmajor
        hdr += b"%08X" % 0  # devminor
        hdr += b"%08X" % 0  # rdevmajor
        hdr += b"%08X" % 0  # rdevminor
        hdr += b"%08X" % len(namez)  # namesize
        hdr += b"%08X" % 0  # check
        out += hdr + namez
        while len(out) % 4:
            out += b"\0"
        out += data
        while len(out) % 4:
            out += b"\0"
        ino += 1
    # Trailer: the end-of-archive record.
    namez = b"TRAILER!!!\0"
    hdr = b"070701" + b"00000000" * 8 + b"%08X" % len(namez) + b"00000000"
    out += hdr + namez
    while len(out) % 4:
        out += b"\0"
    return bytes(out)


def firmware_archive():
    """The smallest archive the loader and the stub accept: a couple of files."""
    return newc_cpio(
        [
            ("firmware/readme", 0o100644, b"bramble firmware archive for the uefi test\n"),
            ("firmware/dummy.bin", 0o100644, bytes(range(256)) * 4),
        ]
    )


def build():
    run([CARGO, "build", "--release", "--target", "x86_64-unknown-uefi",
         "--target-dir", "target/uefi"], UEFI)
    run([CARGO, "build", "--release", "--target", "x86_64-unknown-none",
         "--target-dir", "target/uefi-stub"], STUB)
    for path in (LOADER, KERNEL):
        if not os.path.exists(path):
            sys.exit("missing build output: " + path)


def stick(tmp):
    folder = os.path.join(tmp, "esp")
    os.makedirs(os.path.join(folder, "EFI", "BOOT"))
    shutil.copyfile(LOADER, os.path.join(folder, "EFI", "BOOT", "BOOTX64.EFI"))
    shutil.copyfile(KERNEL, os.path.join(folder, "bramble-wyse.img"))
    with open(os.path.join(folder, "bramble-firmware.cpio"), "wb") as f:
        f.write(firmware_archive())
    vars_copy = os.path.join(tmp, "vars.fd")
    shutil.copyfile(VARS_FD, vars_copy)
    return folder, vars_copy


def boot(folder, vars_copy):
    cmd = [
        QEMU,
        "-M", "q35",
        "-m", "2G",
        "-smp", "4",
        "-display", "none",
        "-serial", "stdio",
        "-no-reboot",
        "-drive", "if=pflash,format=raw,readonly=on,file=" + CODE_FD,
        "-drive", "if=pflash,format=raw,file=" + vars_copy,
        "-device", "qemu-xhci",
        "-drive", "if=none,id=stick,format=raw,file=fat:rw:" + folder,
        "-device", "usb-storage,drive=stick",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
    ]
    print("+", " ".join(cmd))
    try:
        r = subprocess.run(cmd, capture_output=True, timeout=TIMEOUT)
    except subprocess.TimeoutExpired as e:
        return e.stdout or b"", None
    return r.stdout, r.returncode


def main():
    build()
    tmp = tempfile.mkdtemp(prefix="bramble-uefi-")
    try:
        folder, vars_copy = stick(tmp)
        out, code = boot(folder, vars_copy)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    text = out.decode("utf-8", "replace")
    print("--- serial output ---")
    for line in text.splitlines():
        if line.startswith("stub:") or line.startswith("bramble-uefi:"):
            print(line)
    print("--- end ---")
    print("qemu exit status:", code)

    seen = [l for l in text.splitlines() if l.startswith("stub:")]
    ok = code == EXIT_OK
    if not ok:
        print("FAIL: expected exit status %d" % EXIT_OK)
    at = 0
    for want in EXPECTED:
        while at < len(seen) and not seen[at].startswith(want):
            at += 1
        if at == len(seen):
            print("FAIL: missing stub line %r" % want)
            ok = False
            break
        at += 1
    if ok:
        print("PASS")
        return 0
    print("FAIL")
    return 1


if __name__ == "__main__":
    sys.exit(main())
