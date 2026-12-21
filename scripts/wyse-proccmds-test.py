#!/usr/bin/env python3
"""ps, pgrep, pkill, killall and stat on the Wyse, as root and as an ordinary user.

usage: wyse-proccmds-test.py [--show] STICK

The programs they look at are started by this test inside the emulator. --show prints every answer.
"""
import argparse, importlib.util, os, re, shutil, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("login", os.path.join(HERE, "wyse-login-test.py"))
login = importlib.util.module_from_spec(spec)
spec.loader.exec_module(login)
PROMPT = r"root@bramble:[^\n]*# "
ZSH = r"root@bramble [^\n]*# "
ap = argparse.ArgumentParser()
ap.add_argument("stick")
ap.add_argument("--show", action="store_true")
A = ap.parse_args()

PGREP = r"usage: pgrep \[-afilnoqvx\]"
PKILL = r"usage: pkill \[-signal\]"
AUX = r"USER +PID %CPU %MEM +VSZ +RSS TTY +STAT START +TIME COMMAND"
M1 = r"(?m)^\s*\d+\s*$"
# What is asked, the command line for zsh, its status, what the answer has, what it has not.
# In a command line @S is the number of the sleep started first, @A of ann's.
ROWS = [
    # ps: the old layouts
    ("ps as ever", "ps", 0, r"(?m)^    PID TTY          TIME CMD$[\s\S]* zsh\n[\s\S]* sleep\n", r"kernel|launchd|3602"),
    ("ps aux, the whole command line", "ps aux", 0, AUX + r"[\s\S]*sleep 3601\n", None),
    ("ps auxc, the name alone", "ps auxc", 0, r"(?m) sleep$", r"sleep 3601"),
    ("ps -aux is ps aux", "ps -aux", 0, AUX, None),
    ("ps -ef", "ps -ef", 0, r"UID +PID +PPID +C STIME TTY +TIME CMD\n[\s\S]* sleep 3601\n", None),
    ("ps ax", "ps ax", 0, r"(?m)^    PID TTY          TIME CMD$[\s\S]* sleep 3601\n", None),
    # ps: columns
    ("one process, no header", "ps -o pid= -p @S", 0, r"\n +@S\n", "PID"),
    ("a sleeping program", "ps -o stat= -p @S", 0, r"\nS\w* *\n", None),
    ("two columns, no header", "ps -o pid= -o comm= -p @S", 0, r"\n +@S sleep\n", "PID"),
    ("names of the headers", "ps -o pid=ID,ppid,command=WHAT -p @S", 0, r"\n +ID +PPID WHAT\n +@S +\d+ sleep 3601\n", None),
    ("a list with blanks", "ps -p @S -o \"pid args\"", 0, r"\n +PID ARGS\n +@S sleep 3601\n", None),
    ("the age and the start", "ps -o etime,start,lstart,time -p @S", 0,
     r"ELAPSED STARTED STARTED +TIME\n +0[0-9]:\d\d +\d{1,2}:\d\d[AP]M +[A-Z][a-z]{2} [A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d 20\d\d +0:00\.\d\d\n", None),
    ("the numbers of the owner", "ps -o user,uid,ruid,gid,pgid,sess,stat,tt,tty,ni,pri -p @A", 0, r"USER +UID +RUID +GID +PGID +SESS STAT +TT TTY +NI PRI\nann +(\d+) +\1 ", None),
    ("the loads", "ps -o %cpu,%mem,pcpu,pmem,rss,vsz,vsize -p @S", 0, r"%CPU %MEM +%CPU %MEM +RSS +VSZ +VSZ\n +\d+\.\d +\d+\.\d ", None),
    ("a keyword there is not", "ps -o pid,foo -p @S", 0, r"ps: foo: keyword not found[\s\S]*\n +@S\n", None),
    ("no keyword at all", "ps -o foo", 1, r"foo: keyword not found\nps: no valid keywords; valid keywords:\n%cpu %mem args", None),
    ("the list of keywords", "ps -L", 0, r"%cpu %mem args comm command", None),
    ("more columns", "ps -O etime -p @S", 0, r" +PID +ELAPSED +TT STAT +TIME COMMAND\n", None),
    ("-j", "ps -j -p @S", 0, r"USER +PID +PPID +PGID +SESS JOBC STAT +TT +TIME COMMAND\nroot +@S ", None),
    ("-l", "ps -ww -l -p @S", 0, r" +UID +PID +PPID +F CPU PRI NI +SZ +RSS WCHAN +S +ADDR TTY +TIME CMD\n", None),
    ("-v", "ps -ww -v -p @S", 0, r" +PID STAT +TIME +SL +RE PAGEIN +VSZ +RSS +LIM +TSIZ +%CPU %MEM COMMAND\n", None),
    ("two processes", "ps -o pid= -p @S,@A", 0, r"\n +@S\n +@A\n|\n +@A\n +@S\n", None),
    ("a user's", "ps -U ann -o user=,command=", 0, r"ann sleep 3602\n", r"(?m)^root "),
    ("-u with a user", "ps -u ann -o command=", 0, r"\nsleep 3602\n", "3601"),
    ("nobody there", "ps -p 999999 -o pid=", 1, None, r"\d{6}"),
    ("a wrong number", "ps -p abc", 1, r"ps: Invalid process id: abc", None),
    ("a wrong user", "ps -U nosuch", 1, r"ps: No user named 'nosuch'", None),
    ("a wrong letter", "ps -Z", 1, r"ps: illegal option -- Z\nusage: ps ", None),
    ("a letter without its value", "ps -o", 1, r"option requires an argument -- o", None),
    ("the busiest first", "ps -A -r -o pid= | head -1", 0, r"\n +\d+\n", None),
    # pgrep
    ("by name", "pgrep -u root sleep", 0, r"\n@S\n", r"\n@A\n"),
    ("an expression", "pgrep \"^sl(ee|aa)p\\$\"", 0, r"\n@S\n", None),
    ("part of the line", "pgrep -f \"sleep 360[1]\"", 0, r"\n@S\n", "@A"),
    ("the whole name", "pgrep -x slee", 1, None, r"\n\d+\n"),
    ("the whole name, right", "pgrep -x sleep", 0, r"\n@S\n", None),
    ("the whole line", "pgrep -fx \"sleep 3601\"", 0, r"\n@S\n", "@A"),
    ("either case", "pgrep -i SLEEP", 0, r"\n@S\n", None),
    ("with the name", "pgrep -l -f 3601", 0, r"\n@S sleep 3601\n", None),
    ("in one line", "pgrep -d , sleep", 0, r"\n\d+(,\d+)+\n", None),
    ("the newest and the oldest", "pgrep -n sleep; pgrep -o sleep", 0, r"\n\d+\n\d+\n", r"\n\d+\n\d+\n\d+\n"),
    ("both at once", "pgrep -n -o sleep", 3, "mutually exclusive", None),
    ("a user's", "pgrep -u ann sleep", 0, r"\n@A\n", r"\n@S\n"),
    ("a list of users", "pgrep -u ann,root sleep", 0, r"\n@S\n[\s\S]*@A\n|\n@A\n[\s\S]*@S\n", None),
    ("a wrong user", "pgrep -u nosuch sleep", 2, "Unknown user `nosuch'", None),
    ("not itself", "pgrep pgrep", 1, None, r"\n\d+\n"),
    ("not itself by its line", "pgrep -f \"pgrep -f\"", 1, None, r"\n\d+\n"),
    ("quiet", "pgrep -q sleep", 0, None, r"\n\d+\n"),
    ("nothing found", "pgrep nosuchthing", 1, None, r"\n\d+\n"),
    ("no pattern", "pgrep", 2, PGREP, None),
    ("an empty pattern", "pgrep \"\"", 2, r"Cannot compile regular expression `'", None),
    ("a broken expression", "pgrep \"[\"", 2, r"Cannot compile regular expression `\['", None),
    ("a wrong letter", "pgrep -Z x", 2, r"illegal option -- Z\n" + PGREP, None),
    # pkill and killall: what must signal nothing
    ("pkill without a pattern", "pkill", 2, PKILL, None),
    ("pkill -9 without a pattern", "pkill -9", 2, PKILL, None),
    ("pkill with an empty pattern", "pkill -9 \"\"", 2, "Cannot compile", None),
    ("pkill -x with an empty pattern", "pkill -9 -x \"\"", 2, "Cannot compile", None),
    ("killall without a name", "killall", 1, r"usage: killall", None),
    ("killall with an empty name", "killall -9 \"\"", 1, r"usage: killall", None),
    ("all of them are still there", "pgrep -f \"sleep 360[12]\"", 0, r"\n@S\n", None),
    ("pkill asks with 0", "pkill -0 -l -f \"sleep 3601\"", 0, r"\nkill -0 @S\n", None),
    ("killall only says it", "killall -s sleep", 0, r"\nkill -TERM @S\n", None),
    ("killall -d", "killall -d -u ann sleep", 0, r"uid:0\nnprocs \d+\nsig:15, cmd:sleep, pid:@A\n", None),
    ("killall by expression", "killall -s -m \"^sl.*p\\$\"", 0, r"\nkill -TERM @S\n", None),
    ("killall, none", "killall nosuchthing", 1, r"No matching processes were found", None),
    ("killall -q, none", "killall -q nosuchthing", 1, None, "No matching"),
    ("killall -l", "killall -l", 0, r"HUP INT QUIT ILL TRAP ABRT BUS FPE KILL USR1 SEGV USR2 PIPE ALRM TERM STKFLT\nCHLD CONT", None),
    ("the kernel hears nothing", "pkill -9 -x kernel; killall -9 kernel", 1, "No matching processes", None),
    ("they are still there", "ps -o pid= -p @S,@A", 0, r"\n +@S\n", None),
    # an ordinary user
    ("ann may not end root's", "sudo -u ann pkill -f \"sleep 3601\"", 1, r"pkill: signalling pid @S: Operation not permitted", None),
    ("nor launchd", "sudo -u ann pkill launchd", 1, r"Operation not permitted", None),
    ("killall looks at hers only", "sudo -u ann killall windowserver", 1, r"No matching processes belonging to you were found", None),
    ("root's is still there", "pgrep -fx \"sleep 3601\"", 0, r"\n@S\n", None),
    ("she may end her own", "sudo -u ann pkill -l -f \"sleep 360\"; sleep 1; pgrep -f \"sleep 3602\"", 1, r"\nkill -15 @A\n", None),
    ("root ends his", "pkill -f \"sleep 3601\"; sleep 1; pgrep -f \"sleep 3601\"", 1, None, r"\n@S\n"),
    # stat
    ("stat as ever", "stat /tmp/t/f", 0, r"  File: /tmp/t/f\n  Size: 6034 +Blocks: 12 +IO Block: 4096   regular file\n", None),
    ("the Mac's fields", "stat -f \"%p %Lp %OLp %Mp%Lp %Sp %.3Sp %z %l %k %HT,%LT\" /tmp/t/f", 0, r"\n100644 644 644 0644 -rw-r--r-- -rw 6034 1 4096 Regular File,\n", None),
    ("widths", "stat -f \"%10z|%-10z|%010z|%Xp|%#Xp|%.6z|%8.3z\" /tmp/t/f", 0, r"\n      6034\|6034      \|0000006034\|81a4\|0x81a4\|006034\|    6034\n", None),
    ("plain text behind a field", "stat -f \"%zH %iL Grün\" /tmp/t/f", 0, r"\n6034H \d+L Grün\n", None),
    ("who may", "stat -f \"%SHp|%SMp|%SLp|%Hp|%#Op\" /tmp/t/f", 0, r"\nrw-\|r--\|r--\|10\|0100644\n", None),
    ("times", "stat -f \"%m %Fm %.3Fm %.0Fm\" /tmp/t/f", 0, r"\n(\d{10}) \1\.000000000 \1\.000 \1\n", None),
    ("times in words", "stat -t %Y-%m-%d -f \"%Sm|%SB\" /tmp/t/f", 0, r"\n(20\d\d-\d\d-\d\d)\|\1\n", None),
    ("owners", "stat -f \"%u:%g %Su:%Sg|%-8Su|%8Sg|%.2Su\" /tmp/t/f", 0, r"\n0:0 root:root\|root    \|    root\|ro\n", None),
    ("a link", "stat -f \"%N%SY|%Y|%T|%HT|%Sp\" /tmp/t/l", 0, r"\n/tmp/t/l -> f\|f\|@\|Symbolic Link\|l", None),
    ("what it points to", "stat -L -f \"%HT %z\" /tmp/t/l", 0, r"\nRegular File 6034\n", None),
    ("a folder", "stat -f \"%T %HT\" /tmp/t", 0, r"\n/ Directory\n", None),
    ("the shell form", "stat -s /tmp/t/f", 0, r"\nst_dev=\d+ st_ino=\d+ st_mode=0100644 st_nlink=1 st_uid=0 st_gid=0 st_rdev=0 st_size=6034 st_atime=\d+ st_mtime=\d+ ", None),
    ("the list form", "stat -F /tmp/t/f /tmp/t/l", 0, r"\n-rw-r--r-- 1 root root 6034 [A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d 20\d\d /tmp/t/f\nl[rwx-]+ 1 root root \d+ .* /tmp/t/l@ -> f\n", None),
    ("the block", "stat -x /tmp/t/f", 0, r"  File: \"/tmp/t/f\"\n  Size: 6034 +FileType: Regular File\n  Mode: \(0644/-rw-r--r--\) +Uid: \( +0/ +root\)  Gid: \( +0/ +root\)\nDevice: 0,1   Inode: \d+ +Links: 1\nAccess: ", None),
    ("without a line's end", "stat -n -f %z, /tmp/t/f /tmp/t; echo", 0, r"\n6034,\d+,", None),
    ("signs", "stat -f \"%@%%%t|%n|\" /tmp/t/f", 0, r"\n1%\t?.*\|\n\|\n", None),
    ("what means nothing", "stat -f %q /tmp/t/f", 1, r"stat: %q: bad format", None),
    ("nor this", "stat -f %Sz /tmp/t/f", 1, r"stat: %Sz: bad format", None),
    ("two forms", "stat -l -r /tmp/t/f", 1, r"can't use format 'l' with 'r'", None),
    ("no such file", "stat -f %z /tmp/t/no /tmp/t/f", 1, r"stat: /tmp/t/no: stat: No such file or directory\n6034\n|6034\nstat: ", None),
    ("no such file, quietly", "stat -q -f %z /tmp/t/no", 1, None, "No such"),
    ("Linux's fields", "stat -c \"%a %A %s %n %U %G %u %g %h %f %F\" /tmp/t/f", 0, r"\n644 -rw-r--r-- 6034 /tmp/t/f root root 0 0 1 81a4 regular file\n", None),
    ("Linux's times", "stat -c \"%Y %y\" /tmp/t/f", 0, r"\n\d{10} 20\d\d-\d\d-\d\d \d\d:\d\d:\d\d\.000000000 [+-]\d{4}\n", None),
    ("Linux's names", "stat -c %N /tmp/t/l /tmp/t/f", 0, r"\n'/tmp/t/l' -> 'f'\n'/tmp/t/f'\n", None),
    ("Linux's kinds", "stat -c %F /tmp/t /tmp/t/l /tmp/t/e /dev/null", 0, r"\ndirectory\nsymbolic link\nregular empty file\ncharacter special file\n", None),
    ("--format and --printf", "stat --format=%s /tmp/t/f; stat --printf=\"%s\\\\n%a\\\\n\" /tmp/t/f", 0, r"\n6034\n6034\n644\n", None),
    ("a volume", "stat -c %m /Packages /tmp/t/f", 0, r"\n/Packages\n/\n", None),
    ("nothing to look at", "stat", 1, "missing operand", None),
    # what stood in the way of this test
    ("bytes without end", "head -c 100000 /dev/zero | wc -c", 0, r"\n *100000\n", None),
    ("lines without end", "head -n 3 /dev/urandom | wc -l", 0, r"\n *3\n", None),
    ("another user", "id ann", 0, r"\nuid=1000\(ann\) gid=1000\(ann\) groups=1000\(ann\)\n", None),
    ("another user's number", "id -u ann; groups ann", 0, r"\n1000\nann\n", None),
    ("no such user", "id nosuch", 1, r"id: nosuch: no such user", None),
]


def main():
    work, bad, m = tempfile.mkdtemp(prefix="wyse-proccmds-"), 0, None

    def run(line, secs=40):
        at = len(m.text)
        m.type(line + "; echo status=$?")
        m.wait(r"\nstatus=\d+", secs)
        m.wait(ZSH, 15)
        text = m.text[at:]
        return "\n" + text[text.index("\n") + 1:] if "\n" in text else text

    try:
        stick = os.path.join(work, "stick.img")
        shutil.copyfile(A.stick, stick)
        for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
            with open(os.path.join(work, name), "wb") as f:
                f.truncate(size)
        m = login.Machine(stick, work, 0)
        m.wait(r"bramble login:", 240)
        m.type("root"); m.wait("Password:", 20)
        m.type("root"); m.wait(PROMPT, 40)
        m.pump(8)
        m.type("zsh"); m.pump(4); m.wait(ZSH, 30)
        m.type("setopt no_banghist; COLUMNS=400; printf 'longenough1\\nlongenough1\\n' | adduser ann"); m.wait("adduser: added ann", 30); m.wait(ZSH, 10)
        run("mkdir /tmp/t; printf %06034d 0 > /tmp/t/f; chmod 644 /tmp/t/f; ln -s f /tmp/t/l; : > /tmp/t/e")
        out = run("sleep 3601 & echo S=$!")
        s = re.search(r"\nS=(\d+)", out)
        run("sudo -u ann zsh -c 'sleep 3602' &")
        m.pump(2)
        for _ in range(10):
            out2 = run("pgrep -u ann -fx 'sleep 3602'")
            a = re.search(r"\n(\d+)\n", out2)
            if a:
                break
            m.pump(1)
        bad += login.check(bool(s and a), "two sleeping programs are there, one of root and one of ann")
        if not (s and a):
            print(out + out2 + run("ps aux"))
            return 1
        s, a = s[1], a[1]
        print("      " + run("ps aux; ps -o pid,ppid,pgid,sess,stat,comm,command").replace("\n", "\n      "), flush=True)
        for what, line, want, yes, no in ROWS:
            line, yes, no = [t and t.replace("@S", s).replace("@A", a) for t in (line, yes, no)]
            out = run(line)
            status = int(re.findall(r"\nstatus=(\d+)", out)[-1])
            ok = status == want and (yes is None or re.search(yes, out)) and (no is None or not re.search(no, out))
            bad += login.check(ok, "%s: %s" % (what, line))
            if not ok or A.show:
                print("      (status %d, expected %d)%s" % (status, want, out[-1200:].replace("\n", "\n      ")), flush=True)
        m.type("exit"); m.pump(2)
        m.off()
        print("%s: %d of %d wrong" % ("FAIL" if bad else "PASS", bad, len(ROWS) + 1))
        return 1 if bad else 0
    finally:
        if m and m.proc.poll() is None:
            m.proc.kill()
            m.proc.wait()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
