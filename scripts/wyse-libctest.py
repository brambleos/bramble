#!/usr/bin/env python3
"""Run the musl libc-test programs on the Wyse machine in QEMU, one line each.

The stage 3 gate (wyse-stage3-test.py) owns the machinery for driving a booted
machine over its serial line, so this reuses its Guest class rather than owning a
second one. The difference is the verdict: a musl test passes when it exits 0 and
prints nothing - the suite is written to be silent on success and to say what is
wrong on the serial line when it is not - so there are no per-case expected exit
codes or verdict lines here, only "exited 0, said nothing" against everything else.

Each test gets a wall-clock budget (--timeout, 60 s by default). A test that takes
the whole machine down, or wedges the console so the next command is never
answered, gets the machine booted again before the next test runs; a boot that
never reaches a shell ends the run. The full text of every non-passing test is
written to the --results file, not truncated to the table.

    python3 -I scripts/wyse-libctest.py --stick build/wyse/libctest-stick.img \
        --apps build/libctest-apps --results build/wyse/libctest-results.txt
"""
import argparse
import importlib.util
import os
import re
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))

# The kernel prints a one-time syscall-latency diagnostic on the serial line when
# the first task of a boot exits (src/shell/group.rs, guarded by an AtomicBool).
# It lands in the window of whichever test ran first and is not that test's
# output, so it is dropped before the "exited 0, said nothing" verdict is read.
KERNEL_NOISE = re.compile(r"^user: first syscall round trip \d+ us\s*$")


def load_stage3():
    """The stage 3 gate module, for its Guest class and its serial-line regexes.

    It is a script, not a package, and its name has hyphens, so it is loaded by
    path. Only its top level runs - constants, the Case list, the classes - its
    main() is behind the __main__ guard and stays put."""
    path = os.path.join(HERE, "wyse-stage3-test.py")
    spec = importlib.util.spec_from_file_location("wyse_stage3_gate", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--stick", required=True, help="the bootable stick image")
    ap.add_argument("--apps", required=True, help="dir of the packed .app files the stick holds")
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--timeout", type=int, default=60, help="wall seconds per test")
    ap.add_argument("--boot-timeout", type=int, default=None)
    ap.add_argument("--only", default=None, help="comma-separated test names to run")
    ap.add_argument("--keep-log", default=None, help="append the whole serial stream here")
    ap.add_argument("--results", default=None, help="write the full per-test record here")
    args = ap.parse_args()

    s3 = load_stage3()
    boot_timeout = args.boot_timeout if args.boot_timeout else s3.BOOT_TIMEOUT

    tests = sorted(f[:-4] for f in os.listdir(args.apps) if f.endswith(".app"))
    if args.only:
        keep = set(args.only.split(","))
        unknown = keep - set(tests)
        if unknown:
            sys.exit("wyse-libctest: --only names no packed app: " + ", ".join(sorted(unknown)))
        tests = [t for t in tests if t in keep]
    if not tests:
        sys.exit("wyse-libctest: no packed apps in " + args.apps)

    monitor = os.path.join(tempfile.gettempdir(), f"libctest-monitor-{os.getpid()}")
    if os.path.exists(monitor):
        os.unlink(monitor)
    guest = s3.Guest(args.stick, args.smp, args.keep_log, None, None, monitor)
    results = []
    out = open(args.results, "w") if args.results else None

    def record(status, name, rc, secs, evidence, body=""):
        results.append((status, name, rc, round(secs, 1)))
        if out:
            out.write(f"==== {status} {name} rc={rc} {secs:.1f}s\n")
            if body and body.strip():
                out.write(body.rstrip() + "\n")
            elif evidence:
                out.write(evidence + "\n")
            out.write("\n")
            out.flush()

    def start_boot():
        """Boot and log in, once and then once more: the host is shared and a boot
        that loses the CPU for a minute is not a kernel fault."""
        for attempt in (1, 2):
            began = time.monotonic()
            guest.boot(False)
            if guest.login(boot_timeout) and guest.sync():
                print(f"        shell reachable in {time.monotonic() - began:.1f} s"
                      f" (boot {attempt})", flush=True)
                return True
            print(f"          boot {attempt} did not reach a shell; trying again", flush=True)
            guest.close()
        return False

    print(f"libc test gate: {len(tests)} programs, {args.smp} cores, stick {args.stick}", flush=True)
    print(f"{'RESULT':7} {'PROGRAM':24} {'RC':>4} {'SECONDS':>7}  EVIDENCE", flush=True)

    if not start_boot():
        print("FAIL  (boot)      no shell prompt; nothing else can be measured", flush=True)
        guest.close()
        if out:
            out.close()
        return 1

    for name in tests:
        before = len(guest.text())
        rc, body, secs = guest.run(name, args.timeout)
        window = "\n".join(
            line for line in guest.text()[before:].splitlines() if not s3.NOISE.match(line)
        )
        body = "\n".join(line for line in body.splitlines() if not KERNEL_NOISE.match(line))
        if rc is None and s3.RESET.search(window):
            record("DOWN", name, None, secs, "the machine reset while it ran")
            print(f"DOWN    {name:24} {'-':>4} {secs:>7.1f}  the machine reset while it ran", flush=True)
            if not start_boot():
                print("FAIL  (boot)      no shell prompt after the reset", flush=True)
                break
            continue
        if rc is None:
            fault = s3.first_kernel_fault(window)
            record("HANG", name, None, secs,
                   f"no exit after {secs:.1f} s of {args.timeout} s" + (f" | kernel: {fault}" if fault else ""),
                   window)
            print(f"HANG    {name:24} {'-':>4} {secs:>7.1f}  no exit within {args.timeout} s"
                  + (f" | kernel: {fault}" if fault else ""), flush=True)
            mark = len(guest.text())
            guest.interrupt()
            m, _, _ = guest.wait(s3.PROMPT.pattern, 15, mark)
            if not m or not guest.alive():
                print("        console did not come back; booting the machine again", flush=True)
                guest.close()
                if not start_boot():
                    print("FAIL  (boot)      no shell prompt after the restart", flush=True)
                    break
            continue
        if rc == 127:
            record("MISSING", name, rc, secs, "the shell could not find it: not packed into this stick")
            print(f"MISSING {name:24} {rc:>4} {secs:>7.1f}  not packed into this stick", flush=True)
            continue
        if rc == 0 and not body.strip():
            record("PASS", name, rc, secs, "")
            print(f"PASS    {name:24} {rc:>4} {secs:>7.1f}", flush=True)
            continue
        # A failure: keep the whole of what it said, and the kernel's own line if
        # it left one, so the row can be acted on without re-running.
        said = body.strip() if body.strip() else f"exit {rc}, said nothing"
        fault = s3.first_kernel_fault(window)
        crash = s3.first_crash(window, name)
        extra = "; ".join(x for x in (crash, fault) if x)
        evidence = f"{said} | kernel: {extra}" if extra else said
        record("FAIL", name, rc, secs, evidence, body if body.strip() else window)
        print(f"FAIL    {name:24} {rc:>4} {secs:>7.1f}  {said[:120]}"
              + (f" | kernel: {extra}" if extra else ""), flush=True)

    guest.close()
    if out:
        out.close()
    passed = sum(1 for r in results if r[0] == "PASS")
    failed = sum(1 for r in results if r[0] == "FAIL")
    hung = sum(1 for r in results if r[0] == "HANG")
    down = sum(1 for r in results if r[0] == "DOWN")
    missing = sum(1 for r in results if r[0] == "MISSING")
    print(f"\nsummary: {passed} PASS, {failed} FAIL, {hung} HANG, {down} DOWN,"
          f" {missing} MISSING of {len(results)} run", flush=True)
    return 0 if failed == hung == down == missing == 0 else 1


if __name__ == "__main__":
    sys.exit(main())