#!/usr/bin/env python3
"""Run one of the Pi's serial test scripts on the Wyse's kernel, unchanged.

usage: python3 -I scripts/wyse-run.py --label NAME [--cpio FILE] [--packages]
        [--test-kernel] [--mem 512M] [--smp N] [--env K=V]... [--size-mib N]
        -- COMMAND [@QEMU@ ...]

The command is the Pi's own invocation of the test script with its QEMU
command replaced by the single token @QEMU@ (it may appear inside one shell
word, which is split). The token is replaced by the Dell's QEMU command:
q35 with OVMF, the stick carrying the test's own cpio as bramble-firmware.cpio
and `console` in cmdline.txt (so the boot ends at the serial login exactly as
the Pi's test image does), a qemu-xhci, one user netdev id n0 (the net tests
rewrite or replace that token, as they do on the Pi), and the isa-debug-exit
port the kernel's `qemu-exit` handshake writes (src/shell/wyse.rs, test_end).

The stick is built fresh under build/wyse/run/ (rebuild every start: a stale
stick would test an old kernel or an old archive). --packages adds the tree's
bramble-packages.cpio (the x86_64 /usr); the tests whose Pi command carries
`usr=@$(PORTS_USR)` in the cpio itself need no flag.

Environment the script sees: BRAMBLE_TARGET, BRAMBLE_USB_BUS (the xhci bus the
extra drives hang on), BRAMBLE_SDHCI (a sdhci-pci + sd-card pair for `if=sd`
substitutes), BRAMBLE_ISA_EXIT (the exit-code translation, see below), and
BRAMBLE_SLOW (the one factor every script scales its own budgets by).

Exit codes: isa-debug-exit turns the byte the kernel writes into the QEMU
status (byte << 1) | 1, and the kernel writes (code << 1) | 1, so a kernel
exit of code c leaves QEMU's process with status 4c + 3 (measured: a clean
power-off exits with 3). Scripts translate with `BRAMBLE_ISA_EXIT`, which
holds the status that means a clean end; the Pi's semihosting path reports
the code itself and leaves the variable at 0.

Standard library only; exits with the test script's status.
"""
import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

OVMF_CODE = os.environ.get("OVMF_CODE", "/opt/homebrew/share/qemu/edk2-x86_64-code.fd")
OVMF_VARS = os.environ.get("OVMF_VARS", "/opt/homebrew/share/qemu/edk2-i386-vars.fd")
EFI = os.path.join(ROOT, "uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi")


def fail(why):
    print(f"wyse-run: {why}")
    raise SystemExit(1)


def stick_path(args):
    return os.path.join(ROOT, "build/wyse/run", args.label + "-stick.img")


def build_stick(args, workdir):
    """The small test stick: the loader, the kernel, this test's cpio, console."""
    stick = stick_path(args)
    os.makedirs(os.path.dirname(stick), exist_ok=True)
    if not args.size_mib:
        args.size_mib = 64
        if args.cpio is None or args.packages or (os.path.exists(args.cpio) and os.path.getsize(args.cpio) > 2 << 20):
            args.size_mib = 512
    if os.path.exists(stick):
        os.remove(stick)
    cmdline = os.path.join(workdir, "cmdline.txt")
    with open(cmdline, "wb") as f:
        f.write(("console\n" if not getattr(args, "append", None) else "console " + args.append + "\n").encode())
    kernel = args.kernel
    if not os.path.exists(kernel):
        fail(f"kernel {kernel} missing; build it (make BOARD=wyse"
             + (", or --test-kernel builds through target/wyse-test)" if args.test_kernel else ")"))
    cpio = args.cpio or os.path.join(ROOT, "build/wyse/bramble-firmware.cpio")
    if not os.path.exists(cpio):
        fail(f"cpio {cpio} missing")
    mk = os.path.join(HERE, "mkstick.py")
    cmd = [sys.executable, "-I", mk, stick, "--size-mib", str(args.size_mib),
           f"EFI/BOOT/BOOTX64.EFI={EFI}", f"bramble-wyse.img={kernel}",
           f"bramble-firmware.cpio={cpio}", f"cmdline.txt={cmdline}"]
    if args.packages:
        packs = os.path.join(ROOT, "build/wyse/bramble-packages.cpio")
        if not os.path.exists(packs):
            fail(f"--packages: {packs} missing (run make BOARD=wyse usbstick)")
        cmd.append(f"bramble-packages.cpio={packs}")
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        fail("mkstick: " + (r.stdout + r.stderr)[-800:])
    return stick


def qemu_command(args, stick, workdir):
    # A fresh vars file per run: a reused one kills USB (wyse-stage2-test.py).
    vars_fd = os.path.join(workdir, "ovmf-vars.fd")
    shutil.copyfile(OVMF_VARS, vars_fd)
    return [
        "qemu-system-x86_64",
        "-machine", "q35", "-cpu", "max",
        "-m", args.mem, "-smp", str(args.smp),
        "-display", "none", "-serial", "stdio", "-no-reboot",
        "-rtc", "base=utc",
        "-drive", "if=pflash,format=raw,readonly=on,file=" + OVMF_CODE,
        "-drive", "if=pflash,format=raw,file=" + vars_fd,
        "-device", "qemu-xhci,id=xhci",
        # snapshot=on: the stick is a test artifact, nothing may persist on it
        # across runs; the tests that study persistence bring their own drives
        # (the card session, the swap sticks) exactly as they do on the Pi.
        "-drive", "if=none,id=stick,format=raw,snapshot=on,file=" + stick,
        "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=0,removable=on",
        "-netdev", "user,id=n0",
        "-device", "virtio-net-pci,netdev=n0",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
    ] + (["-device", "sdhci-pci"] if args.sd else [])


def serve(state_path, extra):
    """Rebuild the stick from the cpio as it stands, then become QEMU."""
    import json
    with open(state_path) as f:
        st = json.load(f)
    args = argparse.Namespace(**st["args"])
    # A test that cuts power mid-boot passes its cut point as a kernel command
    # line, which only the Pi's -kernel path can do. On the stick the loader
    # reads cmdline.txt instead, so the pair is lifted out of the arguments
    # the test added and baked into the stick.
    rest = []
    i = 0
    while i < len(extra):
        if extra[i] == "-append" and i + 1 < len(extra):
            args.append = extra[i + 1]
            i += 2
            continue
        rest.append(extra[i])
        i += 1
    build_stick(args, os.path.dirname(state_path))
    os.execvpe(st["qemu"][0], st["qemu"] + rest, os.environ)


def main():
    argv = sys.argv[1:]
    if argv[:1] == ["--serve"]:
        serve(argv[1], argv[2:])
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", required=True)
    ap.add_argument("--cpio")
    ap.add_argument("--packages", action="store_true")
    ap.add_argument("--test-kernel", action="store_true",
                    help="boot build/wyse/bramble-wyse-test.img (qemu-exit), the default")
    ap.add_argument("--prod-kernel", action="store_true",
                    help="boot the everyday build/wyse/bramble-wyse.img instead")
    ap.add_argument("--kernel")
    ap.add_argument("--mem", default="512M")
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--size-mib", type=int, default=0)
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("--slow", type=int, default=3)
    ap.add_argument("--cpio-cmd", action="append", default=[],
                    help="shell command that (re)builds the --cpio file, run before the stick is made")
    ap.add_argument("--keep-work", action="store_true")
    ap.add_argument("--lazy", action="store_true",
                    help="bake the stick at every emulator start, not now")
    ap.add_argument("--sd", action="store_true",
                    help="add an sdhci-pci so a test's -drive if=sd has a host")
    ap.add_argument("--serve", help=argparse.SUPPRESS)
    if argv[:1] == ["--serve"]:  # already handled above; unreachable
        fail("serve state lost")
    if "--" not in argv:
        fail("no command after --")
    cut = argv.index("--")
    args = ap.parse_args(argv[:cut])
    rest = argv[cut + 1:]
    if not rest:
        fail("empty command after --")
    if not args.kernel:
        args.kernel = (os.path.join(ROOT, "build/wyse/bramble-wyse.img") if args.prod_kernel
                       else os.path.join(ROOT, "build/wyse/bramble-wyse-test.img"))
    workdir = tempfile.mkdtemp(prefix="bramble-wyse-run-")
    code = 1
    try:
        stick = None
        for c in args.cpio_cmd:
            r = subprocess.run(c, shell=True, cwd=ROOT,
                               env={**os.environ, "BOARD": "wyse"})
            if r.returncode != 0:
                fail(f"--cpio-cmd {c!r} ended with {r.returncode}")
        if not args.size_mib:
            # A test cpio of its own fits in 64 MiB; the everyday firmware cpio and
            # the package archive (the --packages stick) need the size usbstick uses.
            # Measured here, after --cpio-cmd has made the one this run uses. One that is not
            # there yet (--lazy: the script makes it) gets the big stick.
            args.size_mib = 64
            if args.cpio is None or args.packages or not os.path.exists(args.cpio) or os.path.getsize(args.cpio) > 2 << 20:
                args.size_mib = 512
        if args.lazy:
            # Some scripts build their own cpio after the runner would have
            # baked the stick (conc, openssh, nginx). In lazy mode @QEMU@
            # expands to this same script with --serve: every time the test
            # starts the emulator, the stick is rebuilt from the cpio as it
            # stands now and the wrapper becomes QEMU.
            import json
            state = os.path.join(workdir, "state.json")
            with open(state, "w") as f:
                json.dump(dict(args=vars(args), qemu=qemu_command(args, stick_path(args), workdir)), f)
            qemu = [sys.executable, "-I", os.path.abspath(__file__), "--serve", state]
        else:
            stick = build_stick(args, workdir)
            qemu = qemu_command(args, stick, workdir)
        cmd = []
        for a in rest:
            if "@QEMU@" in a:
                head, _, tail = a.partition("@QEMU@")
                if head:
                    cmd.append(head)
                cmd.extend(qemu)
                if tail:
                    cmd.append(tail)
            else:
                cmd.append(a)
        env = dict(os.environ)
        env["BRAMBLE_TARGET"] = "x86_64"
        env["BRAMBLE_ZIG"] = "x86_64-linux-musl"
        env["BRAMBLE_USB_BUS"] = "xhci.0"
        # isa-debug-exit turns the byte the kernel writes into the status
        # (byte << 1) | 1, and the kernel writes (code << 1) | 1, so a kernel
        # exit of code c leaves QEMU's process with status 4c + 3. Measured:
        # a clean power-off (code 0) exits with 3.
        env["BRAMBLE_ISA_EXIT"] = "3"
        env["BRAMBLE_SLOW"] = str(args.slow)
        # On the Dell the store is the stick, not an SD card, and it exists:
        # scripts that recite the Pi's no-card wording take it from here.
        env.setdefault("BRAMBLE_PERSIST", "1")
        env.setdefault("BRAMBLE_NO_WIFI", "1")  # the 5070 has no Wi-Fi chip
        for e in args.env:
            if "=" in e:
                env[e.split("=", 1)[0]] = e.split("=", 1)[1]
            else:
                env[e] = "1"
        print(f"wyse-run: {args.label}: stick {stick}, kernel {os.path.basename(args.kernel)}")
        code = subprocess.run(cmd, env=env).returncode
    finally:
        if not args.keep_work:
            shutil.rmtree(workdir, ignore_errors=True)
    return code


if __name__ == "__main__":
    raise SystemExit(main())
