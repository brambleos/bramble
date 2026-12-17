#!/usr/bin/env python3
"""Prove that the Wyse machine switches itself off, by command and by button.

Usage: python3 -I scripts/wyse-poweroff-test.py STICK.img [--button] [--timeout S]
       [--smp N] [--keep-log FILE]

Starts STICK.img in QEMU (q35, UEFI, the stick on USB, snapshot on) and logs in
as root. Then it types `poweroff`, or with --button presses the machine's own
power button through QEMU's monitor, which raises the SCI as a real button does.

PASS needs both facts: the kernel printed its S5 line, and the QEMU process then
ended by itself. A kernel that only halts leaves QEMU running, and a restart
prints a second start line; both fail.
"""

import argparse
import importlib.util
import os
import pathlib
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

spec = importlib.util.spec_from_file_location(
    "wyse_boot_test", pathlib.Path(__file__).resolve().parent / "wyse-boot-test.py")
WBT = importlib.util.module_from_spec(spec)
spec.loader.exec_module(WBT)

START = "bramble-uefi: starting"
S5 = "power: S5, sleep types"
PROMPT = "~# "
OFF_S = 10.0  # after the S5 line: the kernel itself gives up after three


def press_button(path):
    """QEMU's monitor command for a press of the power button."""
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(10)
        s.connect(path)
        s.recv(4096)
        s.sendall(b"system_powerdown\n")
        time.sleep(0.2)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("stick")
    ap.add_argument("--button", action="store_true", help="press the power button instead of typing poweroff")
    ap.add_argument("--timeout", type=float, default=240.0)
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--keep-log", metavar="FILE")
    args = ap.parse_args()
    WBT.preflight()
    work = tempfile.mkdtemp(prefix="wyse-off-")
    nvram, monitor = os.path.join(work, "vars.fd"), os.path.join(work, "mon")
    shutil.copyfile(WBT.VARS_FD, nvram)
    proc = subprocess.Popen([
        WBT.QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(args.smp),
        "-display", "none", "-serial", "stdio", "-monitor", f"unix:{monitor},server,nowait",
        "-drive", f"if=pflash,format=raw,readonly=on,file={WBT.CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={nvram}",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={args.stick}",
        "-device", "usb-storage,drive=stick,bootindex=0",
    ], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    steps = [("bramble login:", "root\n"), ("Password: ", "root\n")]
    if not args.button:
        steps.append((PROMPT, "poweroff\n"))
    talk = WBT.Talk(steps, lambda t: (proc.stdin.write(t), proc.stdin.flush()))
    text, pressed, exited, asked_at, s5_at = "", False, False, None, None
    deadline = time.monotonic() + args.timeout
    try:
        while time.monotonic() < min(deadline, (s5_at or deadline) + OFF_S):
            if select.select([proc.stdout], [], [], 0.2)[0]:
                chunk = os.read(proc.stdout.fileno(), 65536)
                if not chunk:
                    proc.wait(10)
                    exited = True
                    break
                talk.feed(chunk)
                text += WBT.ANSI.sub("", chunk.decode(errors="replace"))
            if talk.finished and asked_at is None and (not args.button or PROMPT in text):
                asked_at = time.monotonic()
                if args.button:
                    press_button(monitor)
                    pressed = True
            if s5_at is None and S5 in text:
                s5_at = time.monotonic()
    finally:
        ended = time.monotonic()
        WBT.terminate(proc)
        shutil.rmtree(work, ignore_errors=True)
        if args.keep_log:
            pathlib.Path(args.keep_log).write_text(text)
    for line in text.splitlines():
        if line.startswith("power:") or any(rx.search(line) for _, rx in WBT.FATALS):
            print(f"serial| {WBT.clip(line)}")
    starts = text.count(START)
    ok = exited and s5_at is not None and starts == 1
    how = "button pressed" if pressed else "poweroff typed" if asked_at and not args.button else "never got to a prompt"
    print(f"{how}; S5 line {'seen' if s5_at else 'MISSING'}; starts {starts}; "
          f"{'machine went off' if exited else 'machine STILL ON'}"
          + (f" {ended - asked_at:.1f} s after the request" if asked_at and exited else ""))
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
