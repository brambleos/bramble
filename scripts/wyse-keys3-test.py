#!/usr/bin/env python3
"""n-keys3: prove the keyboard mends on the serial console, one boot.

usage: python3 -I scripts/wyse-keys3-test.py --out DIR [--stick IMG] [--kernel IMG]
                                                [--cpio CPIO] [--packages CPIO]
                                                [--appdir DIR] [--port N]

Build the hang app first (`make BOARD=wyse hang-apps`), then an everyday stick
(`make BOARD=wyse usbstick`). In one boot:

  1. this tree's kernel and system cpio on a copy of a Wyse stick, through fatput;
  2. `console` in cmdline.txt gives a root shell on the serial line; `desktop present`
     there starts the desktop, and `sendkey` (over the QEMU monitor) goes to the
     desktop only, so the serial shell answers at the same time;
  3. the cases, each checked by the on-disk state (`ls -l`) or the process table
     (`pgrep`) on the serial line - never by the removed "selected icon" log line:
       - Force Quit on the hang app (brought in over the emulated link like procwait):
         Escape in the question leaves the process alive, Return kills it;
       - a desktop icon renames in place: Return keeps (the extension stays),
         Escape gives up, an empty name is refused, a name with '/' is refused,
         a name that already exists is refused, and a file of another owner keeps
         its owner; Cmd-A marks the whole name with its extension, End puts the
         caret at the end of the whole name so Backspace goes into the extension,
         and a folder ("v1.2") has no extension;
       - a focus change into a Terminal while renaming commits the rename, so the
         text you type afterwards arrives in the Terminal and not in the name;
       - lock and unlock while a rename and while Force Quit are open: both are gone;
  4. patterns are anchored to the start of a line, so the echo of a command on the
     shared serial line cannot match it.

Key names are QEMU 11's: the Cmd (Meta) key is `meta_l` (with an underscore), the
modifier combos join with hyphens (`ctrl-meta_l-q`, `meta_l-alt-esc`, `meta_l-spc`),
Return is `ret`, Space `spc`, Backspace `backspace`, Slash `slash`.

The exit status is 0 only when every case that ran passed.
"""
import argparse
import importlib.util
import os
import re
import select
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


s2 = load("s2", "wyse-stage2-test.py")
fatput = load("fatput", "fatput.py")

PROMPT = r"root@bramble:[^\n]*# "
MARK = "k3mark"
# The desktop's own lines (it writes to the same serial stream as the shell). Anchored,
# so a command echoed on the line cannot be mistaken for one of these.
RSTARTED = r"(?m)^(?:root@bramble:~# )?desktop: rename started$"
RKEPT = r"(?m)^(?:root@bramble:~# )?desktop: renamed an icon$"
CANCELLED = r"(?m)^(?:root@bramble:~# )?desktop: rename cancelled$"
SAME = r"(?m)^(?:root@bramble:~# )?desktop: rename ended, the name is the same$"
FQGONE = r"(?m)^(?:root@bramble:~# )?desktop: force quit dismissed$"
REFUSED = r"(?m)^(?:root@bramble:~# )?desktop: rename refused"
FQOPENED = r"(?m)^(?:root@bramble:~# )?desktop: force quit opened$"
FQKILLED = r"(?m)^(?:root@bramble:~# )?desktop: force quit killed an app$"
FQCONFIRM = r"(?m)^(?:root@bramble:~# )?desktop: force quit confirming$"
FQCANCEL = r"(?m)^(?:root@bramble:~# )?desktop: force quit confirm cancelled$"
LOGIN = r"(?m)^(?:root@bramble:~# )?desktop: screen locked for"
READY = r"desktop: \d+x\d+ at scale [0-9.]+, ready in \d+ ms"
# The Cmd key in QEMU 11 sendkey is `meta_l` (underscore); combos join with hyphens.
K_FORCE_QUIT = "meta_l-alt-esc"
K_LOCK = "ctrl-meta_l-q"
K_SPOTLIGHT = "meta_l-spc"


def main():
    a = flags()
    for f in (a.stick, a.kernel, a.cpio, a.packages, os.path.join(a.appdir, "hang.app")):
        if not os.path.exists(f):
            sys.exit("no such file: " + f)
    os.makedirs(a.work, exist_ok=True)
    os.makedirs(a.out, exist_ok=True)
    stick = os.path.join(a.work, "stick.img")
    if os.path.exists(stick):
        os.remove(stick)
    subprocess.run(["cp", "-c", a.stick, stick], check=True)
    for src, name in ((a.kernel, "bramble-wyse.img"), (a.cpio, "bramble-firmware.cpio"),
                      (a.packages, "bramble-packages.cpio")):
        put(stick, src, name)
    with open(os.path.join(a.work, "cmdline.txt"), "w") as f:
        f.write("console\n")
    put(stick, os.path.join(a.work, "cmdline.txt"), "cmdline.txt")
    shutil.copyfile(s2.OVMF_VARS, os.path.join(a.work, "ovmf-vars-0.fd"))
    print("stick: a copy of %s, this tree's kernel and system cpio on it" % os.path.abspath(a.stick), flush=True)
    print("hang app: %s (%d bytes), to be served over the emulated link"
          % (os.path.abspath(os.path.join(a.appdir, "hang.app")),
             os.path.getsize(os.path.join(a.appdir, "hang.app"))), flush=True)

    for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
        p = os.path.join(a.work, name)
        if not os.path.exists(p):
            with open(p, "wb") as f:
                f.write(b"\x00" * size)
    args, mon_path = s2.build_qemu_args(stick, True, a.work, a.smp, a.mem, boot_index=0)
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd = proc.stdout.fileno()
    text, bad = [""], [0]
    results = {}
    fh = open(os.path.join(a.out, "serial.log"), "wb")
    mon = None
    srv = None

    def pump(secs):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.05)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise SystemExit("FAIL: QEMU ended:\n" + text[0][-800:])
                s = s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
                text[0] += s
                fh.write(s.encode())
                fh.flush()

    def at():
        return len(text[0])

    def wait(rx, frm, secs, why, must=True):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if re.search(rx, text[0][frm:]):
                return re.search(rx, text[0][frm:])
            pump(0.2)
            if proc.poll() is not None:
                break
        if must:
            sys.exit("FAIL: nothing matched %r (%s) in %d s; tail:\n%s" % (rx, why, secs, text[0][-700:]))
        return None

    def give(line):
        fd_in = proc.stdin.fileno()
        left = line.encode()
        stop = time.monotonic() + 40
        while left and time.monotonic() < stop:
            if select.select([], [fd_in], [], 0.2)[1]:
                try:
                    n = os.write(fd_in, left)
                except BlockingIOError:
                    continue
                left = left[max(n, 1):]
        if left:
            bad[0] += 1
            print("FAIL the console would not take %r" % line[:40], flush=True)
            return False
        return True

    def ask(cmd, secs=60, show=None):
        frm = at()
        if not give(cmd + "; echo %s-$?\r" % MARK):
            return None
        m = wait(r"(?m)^%s-(\d+)" % MARK, frm, secs, "the console to answer", must=False)
        if m is None:
            bad[0] += 1
            print("FAIL %s: the console did not answer in %d s" % (cmd[:50], secs), flush=True)
            return None
        out = text[0][frm:frm + m.start()]
        out = re.sub(r"(?m)^.*%s-\d+$" % MARK, "", out)
        out = out.split("\n", 1)[-1] if out.startswith(cmd) else out
        if show:
            print("--- %s\n%s" % (show, out.strip()[:6000]), flush=True)
        return out

    def key(k, delay=0.15):
        nonlocal mon
        if mon is None:
            mon = s2.monitor_connect(mon_path)
        if mon is None:
            bad[0] += 1
            print("FAIL no monitor, so no %s" % k, flush=True)
            return
        try:
            mon.sendall(("sendkey " + k + "\n").encode())
        except OSError:
            mon = None
            bad[0] += 1
            print("FAIL monitor would not take %s" % k, flush=True)
            return
        time.sleep(delay)

    def chars(s):
        for c in s:
            key(key_name(c), 0.07)

    def shot(name):
        nonlocal mon
        if mon is None:
            mon = s2.monitor_connect(mon_path)
        if mon is None:
            return None
        ppm = os.path.join(a.out, name + ".ppm")
        if os.path.exists(ppm):
            os.remove(ppm)
        try:
            mon.sendall(b"stop\n")
            time.sleep(0.6)
            mon.sendall(("screendump " + ppm + "\n").encode())
            end = time.monotonic() + 8
            while time.monotonic() < end and not os.path.exists(ppm):
                time.sleep(0.2)
            mon.sendall(b"cont\n")
        except OSError:
            return None
        if not os.path.exists(ppm):
            return None
        png = os.path.join(a.out, name + ".png")
        subprocess.run(["sips", "-s", "format", "png", ppm, "--out", png],
                       check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.remove(ppm)
        return png

    def desk(name):
        return os.path.join("/root/Desktop", name)

    def folder():
        """The names in the desktop folder, read off lines of their own, so neither the echo of
        a command nor an error message that names a file can count as the file."""
        out = ask("ls -1 /root/Desktop | sed 's/^/N:/'", 60)
        names = set(re.findall(r"(?m)^N:(\S+)$", out or ""))
        print("    the folder holds: %s" % (", ".join(sorted(names)) or "nothing"), flush=True)
        return names

    def said(rx, text):
        return re.search(r"(?m)^%s$" % rx, text or "") is not None

    def one_file(name, uid=None, gid=None):
        # The bramble shell is line-oriented and its find has no -exec, so the
        # folder is cleared with a glob (rm -rf /root/Desktop/*) and the file is
        # made with touch. The content does not matter to the rename.
        ask("rm -rf /root/Desktop/* 2>/dev/null; touch %s; %s"
            % (desk(name),
               ("chown %d:%d %s" % (uid, gid, desk(name)) if uid is not None else "true")),
            60)
        pump(4)  # let the desktop pick the file up on its next paint

    def create_user(name, password):
        """Create a login user by driving adduser's two interactive password prompts
        on the serial terminal. adduser refuses a piped password (its secret reader
        rejects non-terminal input), so the password and its confirmation are typed
        as two separate lines. Returns True once `id name` reports the account."""
        frm = at()
        if not give("adduser %s\r" % name):
            return False
        if wait("Password for %s" % re.escape(name), frm, 30,
                "the adduser password prompt", must=False) is None:
            return False
        if not give(password + "\r"):
            return False
        if wait("Type it again", at(), 30, "the adduser confirm prompt", must=False) is None:
            return False
        give(password + "\r")
        wait(r"root@bramble:[^\n]*# ", at(), 40, "adduser to finish", must=False)
        pump(2)
        return "uid=" in (ask("id %s" % name, 30) or "")

    def close_all_windows(n=5):
        """Quit every open window (Cmd+Q on the focused one, repeatedly) so the
        desktop is left with no focused window; only then does a Tab key reach
        the desktop-icon selector. (After login a Terminal is open.)"""
        for _ in range(n):
            key("meta_l-q", 1.2)
        pump(2)

    def begin_rename():
        """Focus the desktop and start an in-place rename; returns a frame marker.

        A Tab cycles the desktop's icons (non-system drives first, then the
        desktop folder's files, alphabetical); Enter only begins a rename for an
        icon that lives in the desktop folder, so Enter on a drive is a no-op.
        We therefore Tab then Enter until the rename actually starts (the first
        real file). close_all_windows first, so the keys reach the desktop, not
        a still-open window."""
        close_all_windows()
        frm = at()
        for _ in range(16):
            frm = at()
            key("tab", 0.7)
            key("ret", 0.7)
            if wait(RSTARTED, frm, 3, "the rename to start", must=False):
                return frm
        return frm

    def case(name, ok, detail):
        results[name] = bool(ok)
        print("  %-24s %s  %s" % (name, "PASS" if ok else "FAIL", detail), flush=True)
        if not ok:
            bad[0] += 1

    def unlock():
        """Type the password on the lock screen; the rename/force-quit are abandoned by then."""
        nonlocal mon
        for _ in range(6):
            pump(2)
            try:
                s2.send_usb(mon, "root\n")
            except OSError:
                pass
            if re.search(r"desktop: root unlocked the screen", text[0]):
                return True
        pump(4)
        return re.search(r"desktop: root unlocked the screen", text[0]) is not None

    try:
        # ---- the console: root shell on the serial line
        wait("bramble login: ", 0, 480, "the login prompt")
        pump(4)
        os.write(proc.stdin.fileno(), b"root\r")
        wait(r"(?i)password", at() - 4, 60, "the password prompt")
        pump(2)
        os.write(proc.stdin.fileno(), b"root\r")
        wait(PROMPT, at() - 4, 120, "the shell prompt")
        if "uid=0(root)" not in (ask("id", 120) or ""):
            sys.exit("FAIL the console ran no command")

        # ---- the desktop: started from the console, the user in through the monitor
        os.write(proc.stdin.fileno(), b"desktop present\r")
        wait(r"windowserver: the desktop has the screen", at() - 16, 120, "the window server to take the screen")
        wait(READY, at() - 40, 240, "the desktop to come up")
        mon = s2.monitor_connect(mon_path)
        if mon is None:
            sys.exit("FAIL no monitor socket, so no desktop keystrokes")
        logged = False
        for _ in range(8):
            pump(3)  # drain the serial line so the login log line lands in text
            try:
                s2.send_usb(mon, "root\n")
            except OSError:
                pass
            if re.search(r"desktop: root logged in|wayland: listening on", text[0]):
                logged = True
                break
        if not logged:
            sys.exit("FAIL the desktop login never took; tail:\n" + text[0][-700:])
        pump(4)
        print("desktop: logged in; driving it with sendkey, the serial shell at the same time", flush=True)

        # ---- the hang app, in over the emulated link (never on the stick)
        srv = serve(os.path.abspath(a.appdir), a.port)
        time.sleep(3)
        ask("curl -f -o /tmp/hang.app http://10.0.2.2:%d/hang.app; chmod 755 /tmp/hang.app; ls -l /tmp/hang.app"
            % a.port, 180, show="the hang app, fetched from the host")
        frm = at()
        give("/tmp/hang.app\r")
        m = wait(r"(?m)^(?:root@bramble:~# )?desktop: started hang\.app as process \d+", frm, 90,
                "the desktop to start the hang app", must=False)
        print("    " + (m.group(0) if m else "the hang app did not start"), flush=True)
        if m is None:
            bad[0] += 1
        time.sleep(4)

        # ---- Force Quit: Escape leaves it alive, Return kills it
        # Escape in the question: the process must still be here.
        frm = at()
        key(K_FORCE_QUIT, 0.9)
        opened = wait(FQOPENED, frm, 12, "force quit to open", must=False)
        key("h", 0.5)  # type-ahead: jump to "Hung" (the hang app), whatever its row
        key("ret", 0.6)
        confirming = wait(FQCONFIRM, frm, 10, "force quit to ask", must=False)
        key("esc", 0.8)
        cancelled = wait(FQCANCEL, frm, 10, "force quit to cancel", must=False)
        key("esc", 0.6)  # the cancel leaves the panel open; a second Escape closes it
        alive = ask("pgrep -f hang.app >/dev/null && echo HANG-ALIVE || echo HANG-DEAD", 60,
                    show="force quit cancelled: the process must still be here")
        case("fq_escape_keeps_proc",
             bool(opened) and bool(confirming) and bool(cancelled) and said("HANG-ALIVE", alive),
             "opened=%s confirming=%s cancelled=%s alive=%s" % (bool(opened), bool(confirming), bool(cancelled), bool(alive)))
        shot("fq-after-escape")

        # Return in the question: it is gone.
        frm = at()
        key(K_FORCE_QUIT, 0.9)
        wait(FQOPENED, frm, 12, "force quit to open again", must=False)
        key("h", 0.5)  # jump to "Hung" again
        key("ret", 0.6)
        wait(FQCONFIRM, frm, 10, "force quit to ask again", must=False)
        key("ret", 1.4)
        killed = wait(FQKILLED, frm, 12, "force quit to kill", must=False)
        gone = ask("pgrep -f hang.app >/dev/null && echo HANG-ALIVE || echo HANG-GONE", 60,
                   show="force quit confirmed: the process must be gone")
        case("fq_return_kills_proc", bool(killed) and said("HANG-GONE", gone),
             "killed=%s gone=%s" % (bool(killed), bool(gone)))
        key("esc", 0.5)  # close the panel if the kill left it open
        shot("fq-after-kill")

        # ---- the rename cases, each on a fresh single-file desktop
        # Return keeps (the extension stays).
        one_file("a.txt")
        frm = begin_rename()
        chars("renamedok")
        key("ret", 1.2)
        kept = wait(RKEPT, frm, 12, "the rename to commit", must=False)
        names = folder()
        case("rename_return_keeps_ext", kept is not None and names == {"renamedok.txt"},
             "committed=%s folder=%s" % (kept is not None, sorted(names)))
        shot("rename-kept")

        # Escape gives up: the desktop says so, and the file is unchanged.
        one_file("b.txt")
        frm = begin_rename()
        chars("zz")
        shot("rename-typing")
        key("esc", 0.6)
        gave_up = wait(CANCELLED, frm, 10, "the rename to be given up", must=False)
        names = folder()
        case("rename_escape_unchanged", gave_up is not None and names == {"b.txt"},
             "cancelled=%s folder=%s" % (gave_up is not None, sorted(names)))

        # Return without a new name is no error.
        frm = begin_rename()
        key("ret", 0.8)
        same = wait(SAME, frm, 10, "the rename to end with the same name", must=False)
        names = folder()
        case("rename_same_name", same is not None and names == {"b.txt"},
             "ended=%s folder=%s" % (same is not None, sorted(names)))

        # Cmd-Backspace clears the field; it must not put the file in the Bin.
        frm = begin_rename()
        key("meta_l-backspace", 0.8)
        names = folder()
        chars("cleared")
        key("ret", 0.8)
        kept = wait(RKEPT, frm, 10, "the rename to commit", must=False)
        after = folder()
        case("rename_cmd_backspace", names == {"b.txt"} and kept is not None and after == {"cleared.txt"},
             "folder before=%s after=%s" % (sorted(names), sorted(after)))

        # Cmd-A marks the whole name with its extension; the next key replaces
        # all of it, so typing a name with a dot gives that name, not "k.md.txt".
        one_file("a.txt")
        frm = begin_rename()
        shot("desk-marked-stem")  # the rename just started: the stem marked, the extension kept
        key("meta_l-a", 0.6)
        shot("desk-cmda-marked")  # after Cmd-A: the whole name, extension included, is marked
        chars("k.md")
        key("ret", 1.2)
        kept = wait(RKEPT, frm, 12, "the rename to commit", must=False)
        names = folder()
        case("cmd_a_whole_name", kept is not None and names == {"k.md"},
             "committed=%s folder=%s (Cmd-A marked the whole name; the next key replaced it)"
             % (kept is not None, sorted(names)))
        shot("cmda-whole")

        # End puts the caret at the end of the whole name, so that Backspace
        # then goes into the extension: a.txt -> a.md.
        one_file("a.txt")
        frm = begin_rename()
        key("end", 0.5)
        key("backspace", 0.4)
        key("backspace", 0.4)
        key("backspace", 0.4)
        chars("md")
        key("ret", 1.2)
        kept = wait(RKEPT, frm, 12, "the rename to commit", must=False)
        names = folder()
        case("end_backspace_edits_ext", kept is not None and names == {"a.md"},
             "committed=%s folder=%s (End joined the .txt; three Backspaces and 'md' left a.md)"
             % (kept is not None, sorted(names)))

        # A folder has no extension: "v1.2" renamed to "v2" becomes "v2", not "v2.2".
        ask("rm -rf /root/Desktop/* 2>/dev/null; chmod 755 /root/Desktop; mkdir -p '%s'" % desk("v1.2"), 60)
        pump(4)
        frm = begin_rename()
        chars("v2")
        key("ret", 1.2)
        kept = wait(RKEPT, frm, 12, "the rename to commit", must=False)
        names = folder()
        case("folder_rename_no_ext", kept is not None and names == {"v2"},
             "committed=%s folder=%s (the folder v1.2 became v2, no extension kept)"
             % (kept is not None, sorted(names)))

        # An empty name is refused.
        one_file("c.txt")
        frm = begin_rename()
        key("backspace", 0.4)  # the stem is marked; one Backspace clears it
        key("ret", 0.8)
        refused = wait(REFUSED, frm, 10, "the rename to refuse", must=False)
        names = folder()
        case("rename_empty_refused", refused is not None and names == {"c.txt"},
             "refused=%s folder=%s" % (refused is not None, sorted(names)))

        # A name with '/' is refused, with a message; Escape closes the message.
        one_file("d.txt")
        frm = begin_rename()
        chars("a/b")
        key("ret", 0.8)
        refused = wait(REFUSED, frm, 10, "the rename to refuse", must=False)
        shot("rename-refused")
        key("esc", 0.8)
        names = folder()
        case("rename_slash_refused", refused is not None and names == {"d.txt"},
             "refused=%s folder=%s" % (refused is not None, sorted(names)))

        # A name that already exists is refused, and neither file's contents change.
        ask("rm -rf /root/Desktop/* 2>/dev/null; echo one > %s; echo two > %s" % (desk("e.txt"), desk("existing.txt")), 60)
        pump(4)
        frm = begin_rename()  # the icons stand in order of their names: e.txt is the first
        chars("existing")
        key("ret", 0.8)
        refused = wait(REFUSED + r": an item with that name already exists", frm, 10, "the rename to refuse", must=False)
        key("esc", 0.8)
        names = folder()
        texts = ask("cat %s %s" % (desk("e.txt"), desk("existing.txt")), 60)
        whole = re.search(r"(?m)^one\ntwo$", texts or "") is not None
        case("rename_existing_refused", refused is not None and names == {"e.txt", "existing.txt"} and whole,
             "refused=%s folder=%s contents unchanged=%s" % (refused is not None, sorted(names), whole))

        # ---- a file owned by another user keeps its owner through a rename (mend 3).
        # There is no chown shell command (it is a syscall only), so the file is made by a
        # real second account: adduser (typed password), a world-writable desktop folder,
        # and `sudo -u foreign touch`. The window server (root) then renames it; fs::rename
        # must leave the owner as foreign, not turn it into root.
        pump(1)
        if create_user("foreign", "password123"):
            ask("rm -rf /root/Desktop/* 2>/dev/null; chmod 777 /root/Desktop; sudo -u foreign touch %s" % desk("foreign.txt"), 60)
            pump(4)
            pre = ask("ls -l %s" % desk("foreign.txt"), 30, show="before: the foreign-owned file")
            begin_rename()
            chars("foreignrenamed")
            key("ret", 1.5)
            wait(RKEPT, at() - 200, 12, "the foreign rename to commit", must=False)
            post = ask("ls -l %s" % desk("foreignrenamed.txt"), 60,
                       show="after: the renamed file must still say foreign, not root")

            def owner_of(s):
                for line in (s or "").splitlines():
                    p = line.split()
                    if len(p) >= 4 and p[0].startswith("-") and ("foreign" in line or "root" in line):
                        return p[2]
                return None

            pre_owner, post_owner = owner_of(pre), owner_of(post)
            case("rename_foreign_keeps_owner",
                 pre_owner == "foreign" and post_owner == "foreign",
                 "owner before=%s after=%s (fs::rename must keep the owner)" % (pre_owner, post_owner))
            shot("rename-foreign")
        else:
            case("rename_foreign_keeps_owner", False,
                 "could not create the foreign account from the console (adduser's interactive prompts)")

        # ---- a focus change into a Terminal while renaming: the name typed so far is kept, and
        # what is typed afterwards runs in the Terminal.
        ask("chmod 755 /root/Desktop; rm -f /tmp/typed-there", 30)
        one_file("t.txt")
        frm = begin_rename()
        chars("kept")
        key(K_SPOTLIGHT, 0.9)
        pump(1.0)
        kept = wait(RKEPT, frm, 10, "the rename to end when Spotlight opens", must=False)
        chars("terminal")
        pump(0.8)
        key("ret", 2.0)
        pump(6)
        chars("touch /tmp/typed-there")
        key("ret", 1.0)
        pump(3)
        there = ask("test -f /tmp/typed-there && echo TYPED-THERE || echo TYPED-NOWHERE", 60)
        names = folder()
        shot("click-terminal")
        case("focus_change_keeps_name", kept is not None and names == {"kept.txt"} and said("TYPED-THERE", there),
             "ended=%s folder=%s the Terminal got the text=%s" % (kept is not None, sorted(names), said("TYPED-THERE", there)))

        # ---- lock and unlock: a rename in flight is given up, the name unchanged
        one_file("l.txt")
        frm = begin_rename()
        chars("zz")
        key(K_LOCK, 1.2)
        locked = wait(LOGIN, frm, 30, "the lock to show the login screen", must=False)
        gave_up = wait(CANCELLED, frm, 5, "the rename to be given up", must=False)
        unlock()
        pump(2)
        names = folder()
        case("lock_rename_gone", locked is not None and gave_up is not None and names == {"l.txt"},
             "locked=%s cancelled=%s folder=%s" % (locked is not None, gave_up is not None, sorted(names)))
        shot("lock-rename")

        # ---- lock and unlock: an open Force Quit is gone (no app gets killed after the unlock)
        give("/tmp/hang.app\r")  # something for the panel to list
        pump(5)
        frm = at()
        key(K_FORCE_QUIT, 0.9)
        opened = wait(FQOPENED, frm, 12, "force quit to open", must=False)
        key(K_LOCK, 1.2)
        locked = wait(LOGIN, frm, 30, "the lock", must=False)
        closed = wait(FQGONE, frm, 5, "force quit to close", must=False)
        unlock()
        pump(2)
        frm = at()
        key("ret", 0.8)  # if the panel were still open, two of these would end an app
        key("ret", 0.8)
        killed = wait(FQKILLED, frm, 6, "force quit to (not) kill", must=False)
        case("lock_forcequit_gone", None not in (opened, locked, closed) and killed is None,
             "opened=%s locked=%s closed by the lock=%s killed=%s"
             % (opened is not None, locked is not None, closed is not None, killed is not None))
        shot("lock-forcequit")

    finally:
        if srv is not None:
            srv.terminate()
        try:
            s2.stop_qemu(proc, clean=False)
        except Exception as e:
            print("stopping QEMU: %s" % e, flush=True)
        fh.close()

    print("serial log: %s; screenshots in %s" % (os.path.join(a.out, "serial.log"), a.out), flush=True)
    print("RESULTS:", flush=True)
    for name in sorted(results):
        print("  %-26s %s" % (name, "PASS" if results[name] else "FAIL"), flush=True)
    print("KEYS3: %s (%d failures)" % ("PASS" if bad[0] == 0 else "FAIL", bad[0]), flush=True)
    return 1 if bad[0] else 0


def key_name(c):
    if c in "abcdefghijklmnopqrstuvwxyz0123456789":
        return c
    if c == " ":
        return "spc"
    if c == "/":
        return "slash"
    if c == "-":
        return "minus"
    if c == ".":
        return "dot"
    return c


def shq(s):
    return "'" + s.replace("'", "'\\''") + "'"


def serve(folder, port):
    return subprocess.Popen([sys.executable, "-m", "http.server", str(port), "--bind", "0.0.0.0",
                             "--directory", folder], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def put(stick, src, name):
    fatput.remove(stick, 2048, name)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), stick, "2048", src, name],
                   check=True, stdout=subprocess.DEVNULL)


def flags():
    p = argparse.ArgumentParser(add_help=True)
    p.add_argument("--stick", default=os.path.join(ROOT, "build/wyse/stick.img"))
    p.add_argument("--kernel", default=os.path.join(ROOT, "build/wyse/bramble-wyse.img"))
    p.add_argument("--cpio", default=os.path.join(ROOT, "build/wyse/bramble-firmware.cpio"))
    p.add_argument("--packages", default=os.path.join(ROOT, "build/wyse/bramble-packages.cpio"))
    p.add_argument("--appdir", default=os.path.join(ROOT, "build/hang-apps"))
    p.add_argument("--port", type=int, default=8098)
    p.add_argument("--work", default="/tmp/wyse-keys3")
    p.add_argument("--out", default="/tmp/wyse-keys3")
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    a = p.parse_args()
    a.work = a.out + "-work"
    return a


if __name__ == "__main__":
    sys.exit(main())
