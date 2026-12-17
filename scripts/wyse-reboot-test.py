#!/usr/bin/env python3
"""Prove stage 1 step 10: `reboot` restarts the machine.

Usage: python3 -I scripts/wyse-reboot-test.py STICK.img [--timeout S] [--smp N]
       [--keep-log FILE]
       python3 -I scripts/wyse-reboot-test.py --selftest

Boots STICK.img the way scripts/wyse-boot-test.py does (q35, EDK2/OVMF,
qemu-xhci, the stick as USB storage, snapshot on), except without -no-reboot:
when the guest asks for a reset, QEMU restarts it instead of dying. The test
logs in as root (the login and keystroke support is the boot test's: imported,
not forked), types `reboot` at the shell, and passes when the serial log shows
a second `bramble-uefi: starting` - the firmware ran again after the reset.

The kernel takes the ACPI FADT reset register first and the 0xCF9 fallback
second (src/arch/x86_64/firmware.rs), printing which one it chose; the report
repeats that line when the log carries it. --selftest runs the transcript
checker on canned serial logs: a pass through the ACPI register, a pass
through the 0xCF9 fallback, a machine that never comes back, and a panic
after the reset.
"""

import argparse
import importlib.util
import os
import pathlib
import select
import shutil
import subprocess
import sys
import tempfile
import time

# Login/keystroke and serial support is the boot test's: import it, do not fork it.
def _import_boot_test():
    path = pathlib.Path(__file__).resolve().parent / "wyse-boot-test.py"
    spec = importlib.util.spec_from_file_location("wyse_boot_test", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

WBT = _import_boot_test()
QEMU, CODE_FD, VARS_FD, ANSI, FATALS = (WBT.QEMU, WBT.CODE_FD, WBT.VARS_FD,
                                        WBT.ANSI, WBT.FATALS)

START = "bramble-uefi: starting"
ENTRY = "bramble: x86_64 entry"
LOGIN = "bramble login:"
RESET = "reset:"
SETTLE_S = 2.0  # after the second start: let the second boot print its entry line


def reset_path(line):
    """Which reset path the kernel report line names."""
    if line is None:
        return "not reported by the kernel"
    body = line.split(":", 1)[1].strip()
    # "no ACPI register" contains the substring "ACPI register": check it first.
    if "no ACPI register" in line:
        return "port 0xCF9 fallback (" + body + ")"
    if "ACPI register" in line:
        return "ACPI FADT reset register (" + body + ")"
    return line


class Checker:
    """Feed serial lines in order; the live runner and the selftest share it.

    PASS is exactly one fact: a second `bramble-uefi: starting`. That line is
    printed by the UEFI app at the top of a boot, so a second one can only
    mean the firmware ran again after a reset. The entry and reset lines are
    reported, not required: the reset line is the kernel's account of which
    register it wrote, and its absence is a finding, not a verdict.
    """

    def __init__(self):
        self.starts = 0
        self.entries = 0
        self.reset = None
        self.fatal = None
        self.done = None

    def feed(self, line):
        for reason, rx in FATALS:
            if rx.search(line):
                self.fatal = (reason, line)
                if self.done is None:
                    self.done = "FAIL"
                    return "fatal"
        if line.startswith(START):
            self.starts += 1
        if line.startswith(ENTRY):
            self.entries += 1
        if line.startswith(RESET):
            self.reset = line
        if self.done is None and self.starts >= 2:
            self.done = "PASS"
            return "pass"
        return None

    def finish(self):
        if self.done is None:
            self.done = "FAIL"
        return self.done

    def rows(self):
        out = [
            ("first boot", "found" if self.entries >= 1 else "MISSING",
             f"{self.entries} entry line(s)"),
            ("second boot", "found" if self.starts >= 2 else "MISSING",
             f"{self.starts} '{START}' line(s)"),
            ("reset path", "found" if self.reset else "MISSING",
             reset_path(self.reset)),
        ]
        if self.fatal:
            out.append(("fatal", "seen", WBT.clip(self.fatal[1])))
        return out


def run_reboot(stick, timeout, smp, keep_log):
    WBT.preflight()
    if not os.path.exists(stick):
        sys.exit(f"wyse-reboot-test: no such stick image: {stick}")
    fd, vars_path = tempfile.mkstemp(suffix=".fd", prefix="wyse-vars-")
    os.close(fd)
    shutil.copyfile(VARS_FD, vars_path)
    # Deliberately no -no-reboot: a guest reset must restart the machine,
    # which is the thing under test.
    cmd = [
        QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(smp),
        "-display", "none", "-serial", "stdio",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
        "-device", "usb-storage,drive=stick,bootindex=0",
    ]
    log = None
    if keep_log:
        try:
            log = open(keep_log, "w")
        except OSError as e:
            sys.exit(f"wyse-reboot-test: cannot write {keep_log}: {e}")
    try:
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    except OSError as e:
        sys.exit(f"wyse-reboot-test: cannot start {QEMU}: {e}")

    checker = Checker()
    talk = WBT.Talk(
        [(LOGIN, "root\n"), ("Password: ", "root\n"), ("~# ", "reboot\n")],
        lambda t: (proc.stdin.write(t), proc.stdin.flush()))

    why = f"timeout after {timeout:g} s"
    settle_deadline = 0.0
    buf = ""
    try:
        deadline = time.monotonic() + timeout
        while True:
            now = time.monotonic()
            if checker.done is not None:
                settle_deadline = max(settle_deadline, now + SETTLE_S)
            left = min(deadline, settle_deadline or deadline) - now
            if left <= 0:
                break
            ready, _, _ = select.select([proc.stdout], [], [], 0.2)
            if not ready:
                continue
            chunk = os.read(proc.stdout.fileno(), 65536)
            if not chunk:
                why = f"QEMU exited with status {proc.poll()} before the second boot"
                break
            talk.feed(chunk)
            buf += chunk.decode(errors="replace")
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                line = ANSI.sub("", line).rstrip("\r")
                if any(line.startswith(p) for p in (START, ENTRY, RESET, "bramble:",
                                                    "acpi:", "smp:", "pci:",
                                                    "ready in", "ok  ", "  ok")) \
                        or LOGIN in line or "Password" in line or "~# " in line:
                    print(f"serial| {WBT.clip(line)}", flush=True)
                if log:
                    log.write(line + "\n")
                    log.flush()
                if checker.feed(line) is not None:
                    break
        if buf:
            line = ANSI.sub("", buf).rstrip("\r")
            if checker.feed(line) is None:
                checker.finish()
    finally:
        WBT.terminate(proc)
        try:
            proc.stdin.close()
        except (OSError, ValueError):
            pass
        if log:
            log.close()
        os.unlink(vars_path)

    verdict = checker.finish()
    print()
    typed = "reboot typed" if talk.finished else f"stalled after {talk.i} of {len(talk.steps)} steps"
    for name, state, detail in checker.rows():
        print(f"  {name:<14} {state:<8} {detail}")
    if verdict == "PASS":
        print("PASS: the machine restarted; a second boot started after `reboot`")
        return 0
    print(f"FAIL: {why}" if verdict == "FAIL" else "FAIL")
    return 1


def selftest():
    ok = True

    def check(name, lines, want, want_reset, want_entries, fatal=None):
        nonlocal ok
        c = Checker()
        for line in lines:
            c.feed(line)
        c.finish()
        problems = []
        if c.done != want:
            problems.append(f"verdict {c.done}, want {want}")
        got_path = reset_path(c.reset)
        if want_reset is not None and c.reset is not None and want_reset not in got_path:
            problems.append(f"reset path {got_path!r}, want {want_reset!r}")
        if c.entries != want_entries:
            problems.append(f"entries {c.entries}, want {want_entries}")
        got_fatal = c.fatal[0] if c.fatal else None
        if got_fatal != fatal:
            problems.append(f"fatal {got_fatal}, want {fatal}")
        if problems:
            ok = False
            print(f"selftest: {name}: FAIL ({'; '.join(problems)})")
        else:
            print(f"selftest: {name}: ok ({want}, {got_path})")

    boot1 = [
        START,
        ENTRY + ", bootinfo at 0x7e767018",
        "bramble: console on 16550 1280x800",
        "smp: 4 of 4 cores online, 3 run apps",
        "ready in 808 us",
        LOGIN + " root",
        "Password: ****",
        "root@bramble:~# reboot",
        "reset: ACPI register io 0xCF9 value 0xF",
        "rebooting",
    ]
    boot2 = [
        START,
        ENTRY + ", bootinfo at 0x7e767018",
        "bramble: console on 16550 1280x800",
    ]
    check("reboot through the FADT register", boot1 + boot2,
          "PASS", "ACPI", 2, None)
    check("reboot through the 0xCF9 fallback",
          boot1[:-2] + ["reset: no ACPI register, port 0xCF9 next"] + boot1[-1:] + boot2,
          "PASS", "0xCF9", 2, None)
    check("no second boot", boot1, "FAIL", "ACPI", 1, None)
    # The reset did happen, so the reboot is proved; the second boot's panic
    # is a finding to report, not a failure of the reboot itself.
    check("panic after the reset is still a passed reboot",
          boot1 + [START, "panic: page fault at 00000000DEADBEEF"],
          "PASS", "ACPI", 1, "panic")
    check("no boot at all", [], "FAIL", None, 0, None)
    print(f"selftest: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser(
        description="Boot a Wyse stick image in QEMU, type `reboot`, and prove the machine restarts.")
    ap.add_argument("stick", nargs="?", help="the USB stick image to boot")
    ap.add_argument("--timeout", type=float, default=240.0, help="seconds for both boots (default 240)")
    ap.add_argument("--smp", type=int, default=4, help="SMP cores for QEMU (default 4)")
    ap.add_argument("--keep-log", metavar="FILE", help="write the serial transcript to FILE")
    ap.add_argument("--selftest", action="store_true", help="run the checker on canned transcripts")
    args = ap.parse_args()
    if args.selftest:
        sys.exit(selftest())
    if not args.stick:
        ap.error("STICK.img is required unless --selftest is given")
    sys.exit(run_reboot(args.stick, args.timeout, args.smp, args.keep_log))


if __name__ == "__main__":
    main()
