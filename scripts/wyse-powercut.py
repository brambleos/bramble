#!/usr/bin/env python3
"""One QEMU at a time: boot a Wyse stick, drive its console, cut power once,
and report which system comes up.

usage: python3 -I scripts/wyse-powercut.py STICK.img
       [--run CMD]... [--cut-after REGEX [--cut-delay S]]
       [--cut-after-line REGEX --cut-delay S]   # cut N seconds after a line
       [--expect REGEX]... [--max S] [--no-nic]

Boots STICK.img with fresh pflash vars, a serial unix socket and a virtio-net
on slirp (drop --no-nic for a run that needs no repository). Logs in as
root/root, runs each --run at the shell prompt, and stops the run when the
first --cut-after marker is seen (plus --cut-delay seconds, default 0), when
every --expect has been seen, or at --max seconds. The stop kills the run's
own qemu process number - found by the qemu-slot wrapper's pid, never by
name. Afterwards it prints which version booted and dumps the bramble-boot.txt
and bramble-update.txt files read back from the image.
"""
import argparse
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))

# The run's own processes, for the signal handlers below.
_run = {"wrapper": None, "qemu": None}


def stop_run(wrapper, qemu_pid, work):
    """Kill the run's own qemu process group, then let the wrapper exit.

    The qemu-slot wrapper is a script whose child is the emulator; killing
    only the script leaves the emulator holding the image lock, and the next
    run on the same stick fails to start. Kill the group instead.
    """
    _run["wrapper"], _run["qemu"] = None, None
    if qemu_pid is not None:
        try:
            os.killpg(os.getpgid(qemu_pid), signal.SIGKILL)
            print(f"killed qemu group {qemu_pid}", flush=True)
        except (ProcessLookupError, OSError):
            try:
                os.kill(qemu_pid, signal.SIGKILL)
                print(f"killed qemu pid {qemu_pid}", flush=True)
            except ProcessLookupError:
                pass
    if wrapper is None:
        return
    try:
        wrapper.wait(timeout=20)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(wrapper.pid), signal.SIGKILL)
        except (ProcessLookupError, OSError):
            pass


def _on_term(*_):
    stop_run(_run["wrapper"], _run["qemu"], None)
    os._exit(143)


signal.signal(signal.SIGTERM, _on_term)
TOOLS = os.environ.get("TOOLS", os.path.expanduser("~/wyse-tasks/tools"))
QEMU_SLOT = os.path.join(TOOLS, "qemu-slot.py")
FATLS = os.path.join(TOOLS, "fatls.py")
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"
MAC = "52:54:00:12:34:56"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick")
    ap.add_argument("--run", action="append", default=[])
    ap.add_argument("--cut-after", default=None)
    ap.add_argument("--cut-after-line", default=None)
    ap.add_argument("--cut-delay", type=float, default=0.0)
    ap.add_argument("--expect", action="append", default=[])
    ap.add_argument("--max", type=float, default=300.0)
    ap.add_argument("--no-nic", action="store_true")
    args = ap.parse_args()

    work = tempfile.mkdtemp(prefix="wyse-powercut-")
    socks = {"serial": f"{work}/serial.sock", "monitor": f"{work}/monitor.sock"}
    for p in socks.values():
        try:
            os.unlink(p)
        except OSError:
            pass
    qemu = [
        "qemu-system-x86_64",
        "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", "4",
        "-display", "none", "-no-reboot",
        "-serial", f"unix:{socks['serial']},server,nowait",
        "-monitor", f"unix:{socks['monitor']},server,nowait",
        "-drive", "if=pflash,format=raw,readonly=on,file=" + CODE_FD,
        "-drive", f"if=pflash,format=raw,file={os.path.join(work, 'vars.fd')}",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,file={os.path.abspath(args.stick)}",
        "-device", "usb-storage,drive=stick,bootindex=0",
    ]
    if not args.no_nic:
        qemu += ["-netdev", "user,id=n0", "-device", f"virtio-net-pci,netdev=n0,mac={MAC}"]
    subprocess.run(["cp", VARS_FD, os.path.join(work, "vars.fd")], check=True)

    log = open(os.path.join(work, "serial.log"), "wb")
    wrapper = subprocess.Popen(
        [sys.executable, "-I", QEMU_SLOT, "--limit", "900", "--"] + qemu,
        cwd=os.path.abspath(HERE) + "/..",
        stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
    )
    _run["wrapper"] = wrapper
    log_name = os.path.join(work, "serial.log")

    # The wrapper's single child is the bramble-vm script, whose child is the
    # emulator; both live in one new session, so the group kill below reaches
    # both.
    qemu_pid = None
    t0 = time.time()
    while time.time() - t0 < 30:
        out = subprocess.run(["pgrep", "-P", str(wrapper.pid)], capture_output=True, text=True).stdout.split()
        if out:
            qemu_pid = int(out[0])
            break
        if wrapper.poll() is not None:
            break
        time.sleep(0.5)
    print(f"qemu pid {qemu_pid} (wrapper {wrapper.pid})", flush=True)
    if qemu_pid is None:
        print("the emulator did not start; its output:", flush=True)
        for line in open(log_name, "rb").read().decode("utf-8", "replace").splitlines()[-12:]:
            print("   " + line, flush=True)
        stop_run(wrapper, None, work)
        return
    _run["qemu"] = qemu_pid

    # The serial socket: one reader thread into a shared buffer, teed to a
    # file so the transcript outlives the run and can be watched live.
    buf = bytearray()
    buf_lock = threading.Lock()
    console = open(os.path.join(work, "console.txt"), "wb")

    def reader(s):
        while True:
            try:
                data = s.recv(65536)
            except OSError:
                return
            if not data:
                return
            with buf_lock:
                buf.extend(data)
            console.write(data)
            console.flush()

    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        s.settimeout(120)
        s.connect(socks["serial"])
    except OSError as e:
        print(f"serial connect failed: {e}", flush=True)
        stop_run(wrapper, qemu_pid, work)
        return
    print(f"console: {os.path.join(work, 'console.txt')}", flush=True)
    threading.Thread(target=reader, args=(s, ), daemon=True).start()

    def text():
        with buf_lock:
            return buf.decode("utf-8", "replace")

    def send(cmd):
        s.sendall(cmd.encode() + b"\n")
        print(f"> {cmd}", flush=True)

    def wait_any(marks, timeout):
        """Wait until any of the regex marks appears; return the mark or None."""
        t0 = time.time()
        while time.time() - t0 < timeout:
            t = text()
            for m in marks:
                if re.search(m, t, re.S):
                    return m
            time.sleep(0.2)
        return None

    # Login: the kernel's prompts are not newline terminated.
    if wait_any([r"bramble login: "], 240) is None:
        print("no login prompt", flush=True)
    else:
        time.sleep(0.3)
        send("root")
        if wait_any([r"Password: "], 60) is None:
            print("no password prompt", flush=True)
        else:
            time.sleep(0.3)
            send("root")
            if wait_any([r"root@bramble:~# "], 120) is None:
                print("no shell prompt", flush=True)
    prompt_re = r"root@bramble:~# "

    # The run commands, in order; a command is done when the prompt returns.
    cut_after = re.compile(args.cut_after) if args.cut_after else None
    cut_after_line = re.compile(args.cut_after_line) if args.cut_after_line else None
    t_start = time.time()
    cut_at = None
    for cmd in args.run:
        if wait_any([prompt_re], 60) is None:
            break
        time.sleep(0.3)
        send(cmd)
        wait_any([prompt_re], 240)
        t_now = time.time()
        if cut_after is not None and cut_after.search(text()) and cut_at is None:
            cut_at = t_now + args.cut_delay
        if cut_after_line is not None:
            last = None
            for line in text().splitlines():
                if cut_after_line.search(line):
                    last = line
            if last is not None and cut_at is None:
                cut_at = t_now + args.cut_delay
    if cut_at is None and (cut_after is not None or cut_after_line is not None):
        # The marker may land while waiting out a slow command; give it a
        # final look before the timed stop.
        while time.time() - t_start < args.max:
            t = text()
            if cut_after is not None and cut_after.search(t):
                cut_at = time.time() + args.cut_delay
                break
            if cut_after_line is not None and any(cut_after_line.search(l) for l in t.splitlines()):
                cut_at = time.time() + args.cut_delay
                break
            time.sleep(0.1)

    stopped = "timeout"
    while time.time() - t_start < args.max:
        t = text()
        if cut_at is not None and time.time() >= cut_at:
            stopped = "cut"
            break
        if args.expect and all(re.search(m, t, re.S) for m in args.expect):
            stopped = "done"
            break
        time.sleep(0.2)

    print(f"stopped: {stopped} after {time.time() - t_start:.1f} s", flush=True)
    stop_run(wrapper, qemu_pid, work)

    # Evidence: which version booted, and what the volume says.
    t = open(os.path.join(work, "console.txt"), "rb").read().decode("utf-8", "replace")
    versions = re.findall(r"bramble: kernel (\S+) at 0x", t)
    loader = [l for l in t.splitlines() if "bramble-uefi: slot" in l or "bramble-uefi: warning" in l or "bramble-uefi: bramble-boot" in l]
    updates = [l for l in t.splitlines() if l.startswith("update:")]
    print("=== booted versions seen on this start:", versions[-1] if versions else "none", flush=True)
    for l in loader:
        print("   " + l, flush=True)
    for l in updates:
        print("   " + l, flush=True)
    print("=== volume after the stop:", flush=True)
    for name in ("bramble-boot.txt", "bramble-update.txt"):
        r = subprocess.run([sys.executable, "-I", FATLS, os.path.abspath(args.stick), "--get", name], capture_output=True, text=True, timeout=30)
        body = r.stdout.strip()
        if not body and r.returncode != 0:
            body = "(missing)"
        print(f"--- {name}:", flush=True)
        for line in (body.splitlines() or ["(missing)"]):
            print("   " + line, flush=True)
    print(f"work folder: {work}", flush=True)


if __name__ == "__main__":
    main()
