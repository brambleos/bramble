#!/usr/bin/env python3
"""Boot the Wyse stick and report whether launchd and its boot services come up.

Usage: python3 -I scripts/wyse-launchd-test.py STICK.img [--timeout S] [--smp N]
       [--daemons DIR] [--keep-log FILE] [--selftest]

Stage 3 check: the stick's bramble-firmware.cpio carries the system daemons
(system/, sysapps/, daemons/), and the kernel's service run loop should start
launchd (system/launchd.app) at boot, which in turn starts the daemons whose
plists are not marked Disabled. The boot and the login reuse the Stage 2
machinery (wyse-stage2-test.py): q35, EDK2, the stick as USB storage with
snapshot=on so the image is never written, -display none, and the login typed
one key at a time through the monitor's sendkey (the usb-kbd path - the serial
line stays read-only). Once logged in, the test types `ps ax`.

A service counts as up only when its process is seen: in the ps rows or in a
kernel spawn line ("started <name>.app as process N"). One line is printed per
service, then a verdict. The exit is 0 only when the boot reached ready,
launchd is running, and every daemon whose plist does not mark it Disabled is
running. No false PASS: anything not seen is reported as not up, and a boot
failure fails the test with the kernel's own lines as the evidence.
"""

import argparse
import importlib.util
import os
import re
import select
import shutil
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

HERE = os.path.dirname(os.path.abspath(__file__))

# The kernel names a process after its app bundle; launchd's plists label them
# com.bramble.<name>, sometimes with hyphens the bundle drops (glance-hat's
# bundle is glancehat.app). The spawn line is the same name.
SPAWN_RE = re.compile(r"started (\S+?)\.app as process (\d+)")
# `ps ax` rows: PID TTY TIME CMD (the header line starts with "PID").
PS_ROW_RE = re.compile(r"^\s*(\d+)\s+\S+\s+\S+\s+(.+)$")
PROMPT_RE = re.compile(r"root@bramble:~#")
MISSING_RE = re.compile(r"launchd: .* is missing")


def load_stage2():
    spec = importlib.util.spec_from_file_location("wyse_stage2_test", os.path.join(HERE, "wyse-stage2-test.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def daemon_names(daemons_dir):
    """(label, bundle name, disabled) per plist, sorted by label."""
    out = []
    if not os.path.isdir(daemons_dir):
        return out
    for f in sorted(os.listdir(daemons_dir)):
        if not f.endswith(".plist"):
            continue
        try:
            root = ET.parse(os.path.join(daemons_dir, f)).getroot()
        except ET.ParseError:
            continue
        top = root.find("dict")
        if top is None:
            continue
        keys = [k.text for k in top.findall("key")]
        vals = [v for v in top if v.tag != "key"]
        d = dict(zip(keys, vals))
        label = d.get("Label")
        if label is None or label.text is None:
            continue
        label = label.text
        # <true/> and <false/> carry no text; the tag is the value.
        disabled_el = d.get("Disabled")
        disabled = disabled_el is not None and (disabled_el.tag == "true" or (disabled_el.text or "").strip() == "true")
        name = label.rsplit(".", 1)[-1].replace("-", "")
        out.append((label, name, disabled))
    return out


class Seen:
    """What the run proved: spawn events, ps rows, boot state."""

    def __init__(self):
        self.spawned = {}
        self.ps = {}
        self.launchd_pid = None
        self.ready_line = None
        self.missing_line = None

    def feed(self, line):
        if self.ready_line is None and re.search(r"ready in \d+ us", line):
            self.ready_line = line
        if self.missing_line is None:
            m = MISSING_RE.search(line)
            if m:
                self.missing_line = m.group(0)
        m = SPAWN_RE.search(line)
        if m:
            self.spawned.setdefault(m.group(1), m.group(2))
        m = PS_ROW_RE.match(line)
        if m and m.group(2):
            # `ps ax` shows the command line, as on Linux: the bundle's path first
            # (/System/Library/CoreServices/launchd.app); the name is its last part.
            name = os.path.basename(m.group(2).split()[0])
            if name.endswith(".app"):
                name = name[:-4]
            self.ps[name] = m.group(1)
            if name == "launchd":
                self.launchd_pid = m.group(1)

    def pid_of(self, name):
        if name in self.spawned:
            return self.spawned[name]
        return self.ps.get(name)


# The login typed through the USB keyboard, in order (the Stage 2 sequencer
# drives them; the serial line is only read). The command is `ps ax`, whose
# rows name launchd and every daemon it managed to start; then launchd's own
# log (typed with `<`, no spaces, because the monitor sendkey path can drop
# spaced keys) names why each daemon is not up.
LOGIN_STEPS = [
    (re.compile(r"bramble login:"), "root\n"),   # 0: username
    (re.compile(r"Password:"), "root\n"),        # 1: password
    (re.compile(r"root@bramble:~#"), "ps ax\n"),  # 2: the command
    (re.compile(r"root@bramble:~#"), "cat</var/log/system.log\n"),  # 3: launchd's log
]


def run_boot(s2, stick, workdir, smp, timeout, mem, on_line, log_lines):
    """Boot the stick read-only and type the login + `ps ax` + launchd's log
    over the USB keyboard. Every complete serial line goes to on_line
    (echo/log/Seen); the log-cat output also lands in log_lines. Returns
    (fatal_line, talked) - talked is True when the command was typed and its
    output window (the next root prompt) was seen."""
    steps = LOGIN_STEPS
    s2.LOGIN_STEPS = steps  # the sequencer reads it at feed() time
    # QEMU's sendkey names for the characters the default map misses.
    s2._KEYMAP["/"] = "slash"
    s2._KEYMAP["<"] = "less"
    args, mon = s2.build_qemu_args(stick, True, workdir, smp, mem, boot_index=0)
    proc = s2.start_qemu(args)
    monsock = None
    fatal = None
    talked = False
    try:
        fd = proc.stdout.fileno()
        deadline = time.monotonic() + timeout
        grace = None
        seq = s2.LoginSequencer()
        clean = ""            # cumulative ANSI-stripped stream (for markers)
        linebuf = b""
        prompts_after_cmd = 0
        while True:
            stop_at = deadline if grace is None else min(deadline, grace)
            left = stop_at - time.monotonic()
            if left <= 0:
                break
            r, _, _ = select.select([fd], [], [], left)
            if not r:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            text = chunk.decode("utf-8", "replace")
            clean += s2.strip_ansi(text)
            linebuf += chunk
            while b"\n" in linebuf:
                line, linebuf = linebuf.split(b"\n", 1)
                line = s2.strip_ansi(line.decode("utf-8", "replace")).rstrip("\r").strip()
                if not line:
                    continue
                on_line(line)
                if seq.fired >= len(steps):
                    log_lines.append(line)
                if fatal is None and s2.FATAL_RE.search(line):
                    fatal = line
                if seq.fired >= len(steps) and PROMPT_RE.search(line):
                    prompts_after_cmd += 1
                    if prompts_after_cmd >= 1 and grace is None:
                        # The next root prompt after `cat` ends its output.
                        talked = True
                        grace = time.monotonic() + 3
            while True:
                step = seq.feed(clean)
                if step is None:
                    break
                if monsock is None:
                    monsock = s2.monitor_connect(mon)
                time.sleep(1.5)  # settle: let the guest finish the prompt
                s2.send_usb(monsock, steps[step][1], 0.25)
                seq.mark_fired()
            if fatal is not None:
                break
    finally:
        if monsock is not None:
            try:
                monsock.close()
            except OSError:
                pass
        s2.stop_qemu(proc, clean=False)
    return fatal, talked


def selftest():
    s = Seen()
    for line in [
        "ready in 4217 us",
        "smp: started windowserver.app as process 12 (pid 12) for launchd",
        "    PID TTY          TIME CMD",
        "    12 ?          0:00 windowserver",
        "    41 ?          0:00 launchd",
    ]:
        s.feed(line)
    assert s.ready_line and s.launchd_pid == "41", (s.ready_line, s.launchd_pid)
    assert s.pid_of("windowserver") == "12", s.spawned
    assert s.pid_of("glancehat") is None
    assert daemon_names("/nonexistent") == []
    print("selftest: ok")
    return 0


def main():
    s2 = load_stage2()
    ap = argparse.ArgumentParser()
    ap.add_argument("stick", nargs="?")
    ap.add_argument("--timeout", type=float, default=240.0)
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--mem", default="2G")
    ap.add_argument("--daemons", default=os.path.join(HERE, "..", "build", "daemons"))
    ap.add_argument("--keep-log")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if not args.stick:
        ap.error("a stick image is required")
    if not os.path.exists(args.stick):
        print(f"no stick image at {args.stick}; build it first (make BOARD=wyse usbstick)")
        return 1

    services = daemon_names(os.path.abspath(args.daemons))
    seen = Seen()
    log_lines = []
    log = open(args.keep_log, "w") if args.keep_log else None

    def on_line(line):
        print(f"serial| {line}", flush=True)
        if log:
            log.write(line + "\n")
            log.flush()
        seen.feed(line)

    print(f"booting {args.stick}; expecting launchd and: "
          + ", ".join(n for _, n, dis in services if not dis))
    workdir = tempfile.mkdtemp(prefix="bramble-launchd-")
    try:
        with open(os.path.join(workdir, "emmc-test.img"), "wb") as f:
            f.truncate(256 << 20)
        with open(os.path.join(workdir, "sata-test.img"), "wb") as f:
            f.truncate(1 << 30)
        shutil.copyfile(s2.OVMF_VARS, os.path.join(workdir, "ovmf-vars-0.fd"))
        fatal, talked = run_boot(s2, args.stick, workdir, args.smp,
                                 args.timeout, args.mem, on_line, log_lines)
    finally:
        if log:
            log.close()
        shutil.rmtree(workdir, ignore_errors=True)

    print()
    ok = True
    if seen.missing_line:
        print(f"  boot: {seen.missing_line}")
        ok = False
    elif seen.ready_line:
        print("  boot: reached ready")
    else:
        print("  boot: ready line never seen")
        ok = False
    if fatal:
        print(f"  boot: fatal: {fatal}")
        ok = False
    if not talked:
        print("  ps ax: never reached (login did not complete)")
        ok = False
    if seen.launchd_pid:
        print(f"  launchd: running (pid {seen.launchd_pid})")
    else:
        print("  launchd: NOT running")
        ok = False
    for label, name, disabled in services:
        pid = seen.pid_of(name)
        lines = [l for l in log_lines if label in l or f"{name}.app" in l]
        for l in lines[:5]:
            print(f"  launchd-log| {l[:110]}")
        if disabled:
            print(f"  {label}: disabled in its plist, not started at boot")
        elif pid:
            print(f"  {label}: up (pid {pid})")
        else:
            why = next((l for l in lines if re.search(r"Could not start|exited|failed|cannot|refus", l, re.I)), lines[0] if lines else None)
            reason = ""
            if why:
                reason = " (" + re.sub(r"^\S+ \S+ [^:]+: ", "", why).strip()[:90] + ")"
            print(f"  {label}: NOT up{reason}")
            ok = False
    if ok:
        print("PASS: launchd and every enabled boot service came up")
        return 0
    print("FAIL: launchd or an enabled boot service did not come up")
    return 1


if __name__ == "__main__":
    sys.exit(main())
