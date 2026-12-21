#!/usr/bin/env python3
"""n-fileskeys: prove the Finder-like keyboard in the Files app, one boot.

usage: python3 -I scripts/wyse-fileskeys-test.py --out DIR [--stick IMG] [--kernel IMG]
                                                [--cpio CPIO] [--packages CPIO]

Build an everyday stick (`make BOARD=wyse usbstick`). In one boot:

  1. this tree's kernel and system cpio on a copy of a Wyse stick, through fatput;
  2. `console` in cmdline.txt gives a root shell on the serial line; `desktop present`
     starts the desktop; the Files app is opened from the desktop and driven with
     sendkey (QEMU monitor) while the serial shell does the file bookkeeping;
  3. the cases. Every case is proved by the on-disk state read with `ls -1` (the
     exact name list, the keys3 `folder()` pattern) - a name only counts when it is
     on a line of its own, so an echoed command or an error that names a file cannot
     masquerade as a file. Where the Files app writes its own line to the same
     serial stream (`files: ...`), it is checked too, anchored, exactly as keys3
     checked the desktop's own lines; when that line is not on the console the
     on-disk state alone decides the case, so the test never depends on a log the
     app may not be showing.
     - Return renames in place: the stem is replaced, the extension is kept;
     - Escape gives up, an unchanged name is a no-op; the Escape case is able
       to fail, because a Return and an Escape are pressed after it (an open
       rename would have written the new name);
     - an empty name is refused, a name with '/' is refused, a taken name is
       refused with a message, and none of them touch the file;
     - arrows keep the extension while a name is being typed; End puts the
       caret at the end of the whole name, so that Backspace goes into the
       extension (a.txt -> a.md);
     - a folder has no extension: "v1.2" renamed to "v2" becomes "v2";
     - Cmd-Backspace clears the field and does not put the file in the Bin;
     - Cmd-A marks the whole name with its extension, so the next key replaces
       all of it (a.txt -> k.md);
     - a paste with no mark adds at the end of what was typed (type "ab", paste
       "cd": "abcd");
     - Cmd-C then Cmd-V round-trips the field through the window's clipboard;
     - Cmd-W during a rename keeps the typed name and closes the window (the
       app goes with its last window);
     - Cmd-O / Cmd-Down open, Cmd-Up goes up, Cmd-Shift-N makes an untitled
       folder, and a short burst of letters jumps to the matching name - each
       verified by what lands on disk in the right folder, not by a screen;
     - the same rename works in the list view as in the icon view.

Key names are QEMU 11's: the Cmd (Meta) key is `meta_l`, the modifier combos join
with hyphens (`meta_l-o`, `meta_l-shift-n`, `meta_l-backspace`), Return is `ret`,
Space `spc`, Backspace `backspace`, Slash `slash`.

The exit status is 0 only when every case passed.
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
MARK = "fkmark"
# The Files app's own lines, on the shared serial stream. Anchored, so a command
# echoed on the line cannot match one of these. (The app may or may not put them
# on the console; the on-disk state is the primary evidence, these are a bonus.)
FSTARTED = r"(?m)^(?:root@bramble:~# )?files: rename started$"
FRENAMED = r"(?m)^(?:root@bramble:~# )?files: renamed$"
FCANCELLED = r"(?m)^(?:root@bramble:~# )?files: rename cancelled$"
FSAME = r"(?m)^(?:root@bramble:~# )?files: rename ended, the name is the same$"
FREFUSED = r"(?m)^(?:root@bramble:~# )?files: rename refused"
FAT = r"(?m)^(?:root@bramble:~# )?files: at "
READY = r"desktop: \d+x\d+ at scale [0-9.]+, ready in \d+ ms"
LOGIN = r"(?m)^(?:root@bramble:~# )?desktop: screen locked for"
# QEMU 11 sendkey names: Cmd is `meta_l`; combos join with hyphens.
K_SPOTLIGHT = "meta_l-spc"
K_CMD_O = "meta_l-o"
K_CMD_DOWN = "meta_l-down"
K_CMD_UP = "meta_l-up"
K_CMD_SHIFT_N = "meta_l-shift-n"
K_CMD_BACKSPACE = "meta_l-backspace"
K_CMD_A = "meta_l-a"
K_CMD_C = "meta_l-c"
K_CMD_V = "meta_l-v"
K_CMD_W = "meta_l-w"
K_CMD_ICONS = "meta_l-1"
K_CMD_LIST = "meta_l-2"
K_CMD_HOME = "meta_l-shift-h"


def main():
    a = flags()
    for f in (a.stick, a.kernel, a.cpio, a.packages):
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

    def said(rx, t=None):
        """Anchored match of an app line on the stream so far (default) or a captured blob."""
        blob = text[0] if t is None else (t or "")
        return re.search(r"(?m)^%s$" % rx, blob) is not None

    def folder(path, label=None):
        """The names in a folder, read off whole lines of their own (a name may hold spaces,
        so the tag is parsed to end of line, not at the first gap). Neither an echoed command
        nor an error message can count as a name, because only a whole `N:`-tagged line is read."""
        out = ask("ls -1 %s 2>/dev/null | sed 's/^/N:/'" % path, 60)
        names = set()
        for line in (out or "").splitlines():
            if line.startswith("N:"):
                name = line[2:].strip()
                if name:
                    names.add(name)
        if label is None:
            label = path
        print("    %s holds: %s" % (label, ", ".join(sorted(names)) or "nothing"), flush=True)
        return names

    def doc_folder():
        return folder("/root/Documents", "the folder")

    def has_unnamed(names):
        return any(n.startswith("untitled folder") for n in names)

    def one(name):
        """Leave exactly one file, `name`, in the test folder and let the app pick it up."""
        ask("rm -rf /root/Documents/* 2>/dev/null; touch /root/Documents/%s" % name, 60)
        pump(3)

    def two(names, contents=()):
        ask("rm -rf /root/Documents/* 2>/dev/null; %s"
            % "; ".join("echo %s > /root/Documents/%s" % (contents[i], n) if i < len(contents)
                        else "touch /root/Documents/%s" % n
                        for i, n in enumerate(names)), 60)
        pump(3)

    def pick(name):
        """Type the first letter of `name` to select it in the app (type-ahead), then Enter
        starts an in-place rename; returns a frame marker for matching the app's line."""
        frm = at()
        chars(name[:1])
        key("ret", 0.8)
        pump(1)
        return frm

    def begin(name):
        """Select `name` and start its rename; returns the frame at which it began."""
        return pick(name)

    def case(name, ok, detail):
        results[name] = bool(ok)
        print("  %-26s %s  %s" % (name, "PASS" if ok else "FAIL", detail), flush=True)
        if not ok:
            bad[0] += 1

    def to_docs():
        """From the Files app (at /root), type the folder name and open it."""
        chars("documents")
        key(K_CMD_O, 1.6)
        pump(2)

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

        # ---- the desktop, then the Files app from the desktop
        os.write(proc.stdin.fileno(), b"desktop present\r")
        wait(r"windowserver: the desktop has the screen", at() - 16, 120, "the window server to take the screen")
        wait(READY, at() - 40, 240, "the desktop to come up")
        mon = s2.monitor_connect(mon_path)
        if mon is None:
            sys.exit("FAIL no monitor socket, so no desktop keystrokes")
        logged = False
        for _ in range(8):
            pump(3)
            try:
                s2.send_usb(mon, "root\n")
            except OSError:
                pass
            if re.search(r"desktop: root logged in|wayland: listening on", text[0]):
                logged = True
                break
        if not logged:
            sys.exit("FAIL the desktop login never took; tail:\n" + text[0][-700:])
        pump(3)
        print("desktop: logged in; opening the Files app from it", flush=True)

        # ---- the Files app: Spotlight, the name, Return
        key(K_SPOTLIGHT, 1.0)
        pump(1.0)
        chars("files")
        key("ret", 2.0)
        pump(4)
        running = ask("pgrep -f files.app >/dev/null && echo FILES-UP || echo FILES-DOWN", 40,
                      show="the Files app process, after opening it")
        if not said("FILES-UP", running):
            shot("files-miss")
            sys.exit("FAIL the Files app did not open; tail:\n" + text[0][-700:])
        print("Files app is running; it opens at the home folder", flush=True)

        # ---- the test folder, on disk
        ask("mkdir -p /root/Documents", 30)
        pump(2)
        to_docs()  # into /root/Documents from the home folder
        pump(2)
        at_docs = wait(FAT + r"/root/Documents$", 0, 5, "the app to report the folder", must=False)
        print("    (the app reports the folder: %s)" % ("yes" if at_docs else "line not on the console"), flush=True)

        # ---- RENAME: Return keeps the extension, replacing only the stem
        one("a.txt")
        frm = begin("a")
        shot("rk-marked-stem")  # the rename just started: the stem marked, the extension kept
        chars("renamedok")
        pump(1)
        shot("rk-rename-icon")  # the rename in progress: the stem marked, the extension kept
        key("ret", 1.4)
        kept = wait(FRENAMED, frm, 12, "the rename to commit", must=False)
        names = doc_folder()
        case("rename_return_keeps_ext",
             names == {"renamedok.txt"},
             "folder=%s (a.txt gone, .txt kept) app-line=%s" % (sorted(names), kept is not None))
        shot("rk-kept")

        # Escape gives up; the file is untouched. The case is able to fail:
        # after the Escape, a Return and an Escape are pressed. If the rename
        # were still open, the Return would have written the new name.
        one("b.txt")
        frm = begin("b")
        chars("zz")
        key("esc", 0.8)
        gave_up = wait(FCANCELLED, frm, 10, "the rename to be given up", must=False)
        key("ret", 0.8)   # if the rename were still open, this would commit "zz.txt"
        key("esc", 0.8)   # close whatever the Return brought up
        names = doc_folder()
        case("rename_escape_unchanged",
             names == {"b.txt"},
             "folder=%s cancelled-line=%s" % (sorted(names), gave_up is not None))

        # Arrows keep the extension while a name is being typed.
        one("c.txt")
        begin("c")
        chars("n")          # replace the marked stem "c" -> "n.txt"
        key("down", 0.5)    # an arrow: must not touch the name being typed
        chars("ame")        # -> "name.txt"
        key("ret", 1.2)
        names = doc_folder()
        case("rename_arrows_keep_ext",
             names == {"name.txt"},
             "folder=%s (arrow kept the .txt, the name read on as name.txt)" % sorted(names))

        # End puts the caret at the end of the whole name, so that Backspace
        # then goes into the extension: a.txt -> a.md.
        one("a.txt")
        begin("a")
        key("end", 0.5)
        key("backspace", 0.4)
        key("backspace", 0.4)
        key("backspace", 0.4)
        chars("md")
        key("ret", 1.2)
        names = doc_folder()
        case("end_backspace_edits_ext",
             names == {"a.md"},
             "folder=%s (End joined the .txt; three Backspaces and 'md' left a.md)" % sorted(names))

        # A folder has no extension: "v1.2" renamed to "v2" becomes "v2", not "v2.2".
        ask("rm -rf /root/Documents/* 2>/dev/null; mkdir -p '/root/Documents/v1.2'", 60)
        pump(5)
        begin("v")
        chars("v2")
        key("ret", 1.2)
        names = doc_folder()
        case("folder_rename_no_ext",
             names == {"v2"},
             "folder=%s (the folder v1.2 became v2, no extension kept)" % sorted(names))

        # An empty name is refused with a message; the file is untouched.
        one("d.txt")
        frm = begin("d")
        key("backspace", 0.5)  # the stem is marked; one Backspace clears it
        key("ret", 1.0)
        refused = wait(FREFUSED + r" an empty name", frm, 10, "the rename to refuse", must=False)
        key("esc", 0.8)       # dismiss the message if it is a dialog
        names = doc_folder()
        case("rename_empty_refused",
             names == {"d.txt"},
             "folder=%s refused-line=%s" % (sorted(names), refused is not None))

        # A name with '/' is refused, with a message; the file is untouched.
        one("e.txt")
        frm = begin("e")
        chars("bad/name")
        key("ret", 1.0)
        refused = wait(FREFUSED, frm, 10, "the rename to refuse", must=False)
        key("esc", 0.8)
        names = doc_folder()
        case("rename_slash_refused",
             names == {"e.txt"},
             "folder=%s refused-line=%s" % (sorted(names), refused is not None))
        shot("rk-slash")

        # A name that already exists is refused; neither file's contents change.
        two(["f.txt", "g.txt"], ("one", "two"))
        frm = begin("f")
        chars("g")
        key("ret", 1.0)
        refused = wait(FREFUSED, frm, 10, "the rename to refuse", must=False)
        key("esc", 0.8)
        names = doc_folder()
        texts = ask("cat /root/Documents/f.txt /root/Documents/g.txt", 40)
        whole = re.search(r"(?m)^one\ntwo$", texts or "") is not None
        case("rename_existing_refused",
             names == {"f.txt", "g.txt"} and whole,
             "folder=%s refused-line=%s contents-unchanged=%s" % (sorted(names), refused is not None, whole))

        # An unchanged name is a quiet no-op, not an error.
        one("h.txt")
        frm = begin("h")
        key("ret", 0.8)
        same = wait(FSAME, frm, 10, "the rename to end with the same name", must=False)
        names = doc_folder()
        case("rename_unchanged_noop",
             names == {"h.txt"},
             "folder=%s same-line=%s" % (sorted(names), same is not None))

        # Cmd-Backspace clears the field; it must not put the file in the Bin.
        one("i.txt")
        begin("i")
        chars("junk")
        key(K_CMD_BACKSPACE, 0.8)  # the field is cleared; the file is not trashed
        chars("cleared")
        key("ret", 1.2)
        names = doc_folder()
        in_bin = ask("ls -1 /root/.Bin 2>/dev/null | grep -c '^i.txt$' || true", 40)
        case("cmd_backspace_clears_field",
             names == {"cleared.txt"},
             "folder=%s (i.txt became cleared.txt, and it is not in the Bin: %s)" % (sorted(names), in_bin.strip()))
        shot("rk-cmdbackspace")

        # Cmd-A marks the whole name with its extension; the next key replaces
        # all of it, so typing a name with a dot gives that name, not "k.md.txt".
        one("j.txt")
        begin("j")
        key(K_CMD_A, 0.6)
        shot("rk-cmda-marked")  # after Cmd-A: the whole name, extension included, is marked
        chars("k.md")
        key("ret", 1.2)
        names = doc_folder()
        case("cmd_a_marks_whole_name",
             names == {"k.md"},
             "folder=%s (Cmd-A marked the whole name; the next key replaced it)" % sorted(names))
        shot("rk-cmda")

        # Cmd-C then Cmd-V round-trips the field through the window's clipboard.
        one("k.txt")
        begin("k")
        chars("hello")
        key(K_CMD_C, 0.7)       # copy the stem to the clipboard
        key(K_CMD_BACKSPACE, 0.7)  # clear the field
        key(K_CMD_V, 0.7)       # paste it back
        key("ret", 1.2)
        names = doc_folder()
        case("cmd_cv_clipboard",
             names == {"hello.txt"},
             "folder=%s (Cmd-C copied, Cmd-Backspace cleared, Cmd-V pasted it back)" % sorted(names))

        # A paste with no mark adds at the end of what was typed: type "ab",
        # paste "cd", it is "abcd" (the clipboard was made by copying the stem
        # "cd", so it holds exactly "cd").
        one("w")
        begin("w")
        chars("cd")             # the stem, replaced
        key(K_CMD_C, 0.7)       # the clipboard now holds "cd"
        key(K_CMD_A, 0.6)       # mark the whole name (here: "cd")
        chars("ab")             # replace all of it
        key(K_CMD_V, 0.7)       # paste appends: "abcd"
        key("ret", 1.2)
        names = doc_folder()
        case("paste_appends",
             names == {"abcd"},
             "folder=%s (typed ab, pasted cd: abcd)" % sorted(names))

        # Cmd-O opens (into a folder) and Cmd-Up goes up: proved by which folder an
        # untitled-folder probe lands in after each. The probe is made with Cmd-Shift-N,
        # which creates the folder in the CURRENT folder, so the folder it appears in is
        # the app's current folder at that moment.
        ask("rm -rf /root/Documents/* 2>/dev/null; mkdir -p /root/Documents/openme; touch /root/Documents/openme/seed.txt", 60)
        pump(5)
        chars("openme")          # type-ahead: select openme
        pump(1)
        key(K_CMD_O, 2.0)        # Cmd-O: into openme
        pump(3)
        key(K_CMD_SHIFT_N, 1.5)  # probe: an untitled folder in the current folder
        key("esc", 0.8)
        pump(2)
        openme_names = folder("/root/Documents/openme", "openme")
        key(K_CMD_UP, 2.0)       # Cmd-Up: back to Documents
        pump(3)
        key(K_CMD_SHIFT_N, 1.5)  # probe: an untitled folder in Documents
        key("esc", 0.8)
        pump(2)
        docs_names = folder("/root/Documents", "Documents")
        o_worked = has_unnamed(openme_names)
        u_worked = has_unnamed(docs_names)
        case("cmd_o_open_and_cmd_up",
             o_worked and u_worked,
             "Cmd-O opened openme (probe landed there: %s); Cmd-Up returned to Documents (probe there: %s)"
             % (o_worked, u_worked))
        shot("rk-open-up")

        # Cmd-Shift-N in the current folder makes an untitled folder and starts its rename.
        ask("rm -rf /root/Documents/* 2>/dev/null", 40)
        pump(5)
        key(K_CMD_SHIFT_N, 1.5)
        pump(2)
        key("esc", 0.8)
        pump(2)
        names = doc_folder()
        case("cmd_shift_n_new_folder",
             has_unnamed(names),
             "folder=%s (an untitled folder appeared)" % sorted(names))

        # A short burst of letters jumps to the matching name, and Cmd-O opens it.
        ask("rm -rf /root/Documents/* 2>/dev/null; mkdir -p /root/Documents/apple /root/Documents/banana /root/Documents/cherry; touch /root/Documents/cherry/seed.txt", 60)
        pump(5)
        chars("ch")               # type-ahead: jumps to "cherry"
        pump(1)
        key(K_CMD_O, 2.0)        # Cmd-O: into cherry
        pump(3)
        key(K_CMD_SHIFT_N, 1.5)  # probe lands in cherry if type-ahead and Cmd-O both worked
        key("esc", 0.8)
        pump(2)
        cherry = folder("/root/Documents/cherry", "cherry")
        banana = folder("/root/Documents/banana", "banana")
        case("typeahead_jumps",
             has_unnamed(cherry) and not has_unnamed(banana),
             "the letters landed on cherry (probe there=%s), not banana (probe=%s)"
             % (has_unnamed(cherry), has_unnamed(banana)))

        # The same rename works in the list view as in the icon view. Re-enter Documents
        # first (the previous cases may have navigated the app away), then switch to list.
        key(K_CMD_HOME, 1.0)      # go home (a known folder)
        pump(2)
        chars("documents")
        pump(1)
        key(K_CMD_O, 2.0)         # into Documents
        pump(3)
        key(K_CMD_LIST, 1.0)      # list view
        pump(2)
        one("m.txt")
        pump(3)
        begin("m")
        chars("renamed")
        pump(1)
        shot("rk-rename-list")  # the rename in progress, in the list view
        key("ret", 1.4)
        pump(2)
        names = doc_folder()
        key(K_CMD_ICONS, 1.0)
        pump(1)
        case("list_view_rename",
             "renamed.txt" in names,
             "folder=%s (renamed in the list view, back to icons after)" % sorted(names))
        shot("rk-list-view")

        # Cmd-W during a rename keeps the typed name and closes the window
        # (the app goes with its last window).
        one("w.txt")
        begin("w")
        chars("keptw")
        key(K_CMD_W, 1.5)
        pump(3)
        names = doc_folder()
        alive = ask("pgrep -f files.app >/dev/null && echo FILES-UP || echo FILES-DOWN", 40,
                    show="the Files app process, after Cmd-W during a rename")
        case("cmd_w_keeps_name_closes_window",
             names == {"keptw.txt"} and said("FILES-DOWN", alive),
             "folder=%s app=%s (the name was kept and the window closed)" % (sorted(names), alive.strip()))
        shot("rk-cmdw")

    finally:
        try:
            s2.stop_qemu(proc, clean=False)
        except Exception as e:
            print("stopping QEMU: %s" % e, flush=True)
        fh.close()

    print("serial log: %s; screenshots in %s" % (os.path.join(a.out, "serial.log"), a.out), flush=True)
    print("RESULTS:", flush=True)
    for name in sorted(results):
        print("  %-28s %s" % (name, "PASS" if results[name] else "FAIL"), flush=True)
    print("FILEKEYS: %s (%d failures)" % ("PASS" if bad[0] == 0 else "FAIL", bad[0]), flush=True)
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
    p.add_argument("--out", default=os.path.join(ROOT, "build/wyse/fileskeys"))
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    a = p.parse_args()
    a.work = a.out + "-work"
    return a


if __name__ == "__main__":
    sys.exit(main())
