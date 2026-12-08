#!/usr/bin/env python3
import os
import select
import socket
import subprocess
import sys
import tempfile
import time

TIMEOUT = 180
SHELL = [
    ("cd /tmp && mkdir -p a/b && echo hello world > a/b/f.txt && cat a/b/f.txt", "\r\nhello world\r\n"),
    ("ls a/b", "\r\nf.txt\r\n"),
    ("wc -c < a/b/f.txt", "\r\n12\r\n"),
    ("printf '%s-%03d\\n' x 7", "\r\nx-007\r\n"),
    ("seq 1 5 | sort -r | head -n 2 | tr '\\n' ' '; echo", "\r\n5 4 \r\n"),
    ("grep -n world a/b/f.txt", "\r\n1:hello world\r\n"),
    ("cp -r a c && find c -name '*.txt'", "\r\nc/b/f.txt\r\n"),
    ("mv c d && rm -r d && test -e d || echo gone", "\r\ngone\r\n"),
    ("x=5; echo \"v=$x\" 'q$x' $HOME", "\r\nv=5 q$x /root\r\n"),
    ("cut -d: -f1,3 /etc/passwd", "\r\nroot:0\r\n"),
    ("echo a* /tmp/a/*", "\r\na /tmp/a/b\r\n"),
    ("sha512sum /dev/null | cut -c1-16", "\r\ncf83e1357eefb8bd\r\n"),
    ("cat nothing; echo $?", "cat: nothing: No such file or directory\r\n1\r\n"),
    ("date -d @0", "\r\nThu Jan  1 00:00:00 UTC 1970\r\n"),
    ("printf '10\\n9\\n100\\n' | sort -n | tr '\\n' ,; echo", "\r\n9,10,100,\r\n"),
    ("printf 'a\\na\\nb\\n' | uniq -c | head -n 1", "\r\n      2 a\r\n"),
    ("echo hi | base64 | tee /tmp/b64; base64 -d /tmp/b64", "\r\naGkK\r\nhi\r\n"),
    ("yes | head -n 3 | wc -l", "\r\n3\r\n"),
    ("[ 3 -gt 2 ] && sleep 0.2 && echo bigger", "\r\nbigger\r\n"),
    ("chmod 640 a/b/f.txt && ls -l a/b/f.txt | cut -c1-20", "\r\n-rw-r----- 1 root ro\r\n"),
    ("cd; pwd; cd - ", "\r\n/root\r\n/tmp\r\n"),
    ("du -s a; df | tail -n 1 | cut -c1-5", "\r\n1\ta\r\nramfs\r\n"),
]
MOUSE = [("mouse_move 30 20", "mouse 30 20"), ("mouse_button 1", "buttons 1"), ("mouse_button 0", "buttons 0"), ("mouse_move 0 0 1", "wheel 1"), ("mouse_move 0 0 -1", "wheel -1")]
NAMES = {" ": "spc", "!": "shift-1", "-": "minus", ".": "dot", "\n": "ret", "\t": "tab", "\b": "backspace"}


def keys(text):
    return [NAMES.get(c, c) for c in text]


def main():
    hotplug, qemu = sys.argv[1], sys.argv[2:]
    sock_path = os.path.join(tempfile.mkdtemp(prefix="bramble-"), "monitor")
    cmd = qemu + ["-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    deadline = time.time() + TIMEOUT
    mon = None

    def pump(until, seconds, since=0):
        nonlocal out
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in out[since:]:
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(proc.stdout.fileno(), 4096)
                if not chunk:
                    return until is None
                out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in out[since:]

    def send(line):
        mon.sendall(line.encode() + b"\n")
        time.sleep(0.15)

    try:
        if not pump("bramble login: ", 60):
            print("\nFAIL: kernel did not reach the input test (no USB keyboard or mouse found?)")
            return 1
        if b"mouse with a wheel" not in out:
            print("\nFAIL: the mouse was not set up from its report descriptor (no wheel)")
            return 1
        for _ in range(50):
            try:
                mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                mon.connect(sock_path)
                break
            except OSError:
                time.sleep(0.1)
        time.sleep(0.3)

        def type_text(text):
            for key in keys(text):
                send(f"sendkey {key}")

        def step(text, expect, why, seconds=15):
            start = len(out)
            type_text(text)
            if not pump(expect, seconds, start):
                print(f"\nFAIL: {why}")
                raise SystemExit(1)

        def serial(text, expect, why, seconds=15, prompt=True):
            start = len(out)
            proc.stdin.write(text.encode())
            proc.stdin.flush()
            if not pump(expect, seconds, start):
                print(f"\nFAIL: {why}")
                raise SystemExit(1)
            found = out.index(expect.encode(), start) + len(expect)
            if prompt and not pump("# ", seconds, found):
                print(f"\nFAIL: no prompt after: {why}")
                raise SystemExit(1)

        logins = out.count(b"bramble login: ")
        step("root\nnope\n", "Login incorrect", "a wrong password was not refused")
        end = time.time() + 10
        while out.count(b"bramble login: ") == logins and time.time() < end:
            pump(None, 0.2)
        step("root\nroot\n", "root@bramble:~# ", "root could not log in with the password root")
        if b"Password: ****" not in out:
            print("\nFAIL: the password was typed without feedback")
            return 1
        step("echo hi! b\bok\n", "\r\nhi! ok\r\n", "echo did not print the typed text")
        step("una\t-a\n", "Bramble bramble 0.1.0 #1 aarch64 Bramble", "uname -a, completed with Tab, failed")
        for command, expect in SHELL:
            serial(command + "\r", expect, f"'{command}' did not print {expect!r}")
        serial("cat > /tmp/t\r", "cat > /tmp/t", "cat did not start", prompt=False)
        time.sleep(0.3)
        serial("line one\r\x04", "line one", "typing into cat failed")
        serial("cat /tmp/t\r", "\r\nline one\r\n", "text typed into cat was not saved")
        serial("sleep 100\r", "sleep 100", "sleep did not start", prompt=False)
        time.sleep(0.5)
        serial("\x03", "^C", "Ctrl-C did not stop sleep")
        serial("echo $?\r", "\r\n130\r\n", "an interrupted command did not return 130")
        serial("cd /root\r", "root@bramble:~# ", "cd /root failed", prompt=False)
        step("lsusb\n", "0627:0001  keyboard ", "lsusb did not list the keyboard")
        for command, expect in MOUSE:
            send(command)
            if not pump(expect, 10):
                print(f"\nFAIL: no '{expect}' after '{command}'")
                return 1
        send("device_del kbd")
        if not pump("disconnected", 10):
            print("\nFAIL: unplugged keyboard not noticed")
            return 1
        before = out.count(b" keyboard, ")
        send(f"device_add {hotplug}")
        end = time.time() + 15
        while out.count(b" keyboard, ") == before and time.time() < end:
            pump(None, 0.2)
        if out.count(b" keyboard, ") == before:
            print("\nFAIL: plugged-in keyboard not found")
            return 1
        time.sleep(0.5)
        step("\necho plug\n", "\r\nplug\r\n", "re-plugged keyboard does not type")
        send("sendkey up")
        send("sendkey ret")
        end = time.time() + 10
        while out.count(b"\r\nplug\r\n") < 2 and time.time() < end:
            pump(None, 0.2)
        if out.count(b"\r\nplug\r\n") < 2:
            print("\nFAIL: the up arrow did not recall the last command")
            return 1
        step("poweroff\n", "input test: done", "poweroff did not end the test", 20)
        proc.wait(timeout=20)
        pump(None, 1)
        if proc.returncode != 0:
            print(f"\nFAIL: kernel exited with {proc.returncode}")
            return 1
        print(f"\nPASS: login, {len(SHELL) + 3} shell checks, keyboard, mouse with wheel and hot-plug")
        return 0
    finally:
        if mon:
            mon.close()
        if proc.poll() is None:
            proc.kill()


if __name__ == "__main__":
    sys.exit(main())
