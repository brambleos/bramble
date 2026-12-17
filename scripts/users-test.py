#!/usr/bin/env python3
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("persist", os.path.join(here, "persist-test.py"))
persist = importlib.util.module_from_spec(spec)
spec.loader.exec_module(persist)

PROMPT_ROOT = "root@bramble:~# "


def run(g, command, expect, why, seconds=60):
    g.serial(command + "\n")
    g.expect(expect, why, seconds)


def serial_login(g, name, password):
    g.serial("\n")
    g.expect("bramble login: ", "no login prompt on the serial console")
    g.serial(name + "\n")
    g.expect("Password: ", "no password prompt")
    g.serial(password + "\n")


def accounts_on_card(tmp, sd):
    part = os.path.join(tmp, "check.img")
    with open(sd, "rb") as f:
        f.seek(persist.START * 512)
        open(part, "wb").write(f.read(persist.SECTORS * 512))
    fsck = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    if fsck.returncode != 0:
        raise AssertionError("fsck_msdos found problems:\n" + fsck.stdout + fsck.stderr)
    mnt = os.path.join(tmp, "mnt")
    os.makedirs(mnt, exist_ok=True)
    subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        text = open(os.path.join(mnt, "bramble", "accounts")).read()
    finally:
        subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
    check = subprocess.run([os.environ["FS_HOST"], tmp, "store", "--only", part], capture_output=True, text=True)
    os.remove(part)
    if check.returncode != 0:
        raise AssertionError("the store failed its check:\n" + check.stdout + check.stderr)
    homes = {}
    for line in check.stdout.splitlines()[1:]:
        parts = line.split()
        if len(parts) == 4 and parts[3].count("/") == 2 and parts[3].startswith("/home/"):
            homes[parts[3][6:]] = (parts[0], parts[1])
    return text, homes


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-users-")
    checks = 0
    try:
        sd = persist.card(tmp)
        g = persist.Guest(qemu, tmp, sd)
        try:
            g.expect("keeps every folder on the card", "the SD card was not used for /root", 90)
            g.expect("desktop: ", "the desktop did not start", 90)
            serial_login(g, "root", "root")
            g.expect(PROMPT_ROOT, "root could not log in with the built-in password")
            steps = [
                ("users", "root      0  administrator  /root", "users does not list root"),
                ("printf 'secret123\\nsecret123\\n' | adduser alice", "adduser: added alice (uid 1000) with the home folder /home/alice", "alice was not added"),
                ("adduser alice", "adduser: alice already exists", "a second alice was not refused"),
                ("adduser Bob", "adduser: Bob is not a valid user name", "a name with a capital was not refused"),
                ("printf 'short\\nshort\\n' | adduser bob", "adduser: use at least 8 characters", "a short password was not refused"),
                ("printf 'longenough1\\nlongenough2\\n' | adduser bob", "adduser: the passwords differ, so nothing was changed", "different passwords were not refused"),
                ("printf 'secret999\\nsecret999\\n' | adduser carol", "adduser: added carol (uid 1001)", "carol was not added"),
                ("deluser carol", "deluser: deleted carol; their home folder is kept", "carol was not deleted"),
                ("deluser root", "deluser: you cannot delete the account you are logged in as", "root could delete itself"),
                ("deluser nobody", "deluser: there is no user nobody", "deleting a missing user did not fail"),
                ("printf 'wrongpass\\nnewroot99\\nnewroot99\\n' | passwd", "passwd: that is not the current password, so nothing was changed", "a wrong current password was accepted"),
                ("printf 'root\\nnewroot99\\nnewroot99\\n' | passwd", "passwd: the password for root was changed", "root's password was not changed"),
                # _www is the web server's own account: nobody logs in with it.
                ("cut -d: -f1 /etc/passwd | sort | tr '\\n' ' '; echo", "\r\n_www alice root \r\n", "/etc/passwd does not list exactly root, alice and _www"),
                ("grep alice /etc/passwd", "alice:x:1000:1000:alice:/home/alice:/bin/zsh", "/etc/passwd does not list alice"),
                ("ls -ld /home/alice", "alice", "/home/alice is not owned by alice"),
                ("echo from root > /home/alice/hello.txt; cat /home/alice/hello.txt", "from root", "root cannot write in alice's home folder"),
            ]
            for command, expect, why in steps:
                run(g, command, expect, why)
                g.expect("# ", "no prompt after " + command)
                checks += 1
            run(g, "logout", "bramble login: ", "logout did not return to the login prompt")
            g.serial("alice\n")
            g.expect("Password: ", "no password prompt for alice")
            g.serial("secret123\n")
            g.expect("alice@bramble:~$ ", "alice could not log in with her new password")
            for command, expect, why in [
                ("whoami", "\r\nalice\r\n", "whoami is not alice"),
                ("printf 'x\\nx\\n' | passwd root", "passwd: only root can do this", "alice could change root's password"),
                ("adduser mallory", "adduser: only root can do this", "alice could add a user"),
                ("cat /home/alice/hello.txt", "from root", "alice cannot read her home folder"),
                ("printf 'secret123\\nalicepass2\\nalicepass2\\n' | passwd", "passwd: the password for alice was changed", "alice could not change her own password"),
            ]:
                run(g, command, expect, why)
                g.expect("$ ", "no prompt after " + command)
                checks += 1
            run(g, "logout", "bramble login: ", "alice could not log out")
            serial_login(g, "root", "newroot99")
            g.expect(PROMPT_ROOT, "root could not log in with the new password")
            g.serial("poweroff\n")
            g.expect("Shutting down", "poweroff did not start")
            g.pump(None, 1.0)
        finally:
            g.close()
        text, homes = accounts_on_card(tmp, sd)
        lines = [l for l in text.splitlines() if l and not l.startswith("#")]
        if lines[-1] != "end" or [l.split(":")[0] for l in lines[:-1]] != ["root", "alice"]:
            raise AssertionError("bramble/accounts on the card is wrong:\n" + text)
        if not all(l.split(":")[1].startswith("$6$rounds=20000$") for l in lines[:-1]):
            raise AssertionError("the changed passwords are not hashed with 20000 rounds:\n" + text)
        if "alice" not in homes or "carol" not in homes:
            raise AssertionError(f"the store's home folders are {homes}")
        if homes["alice"] != ("40700", "1000:1000") or homes["carol"][0] != "40700":
            raise AssertionError(f"home folders are not private to their owners: {homes}")
        checks += 1
        g = persist.Guest(qemu, tmp, sd)
        try:
            g.expect("2 accounts from bramble/accounts", "the accounts were not loaded from the card at the second boot", 90)
            g.expect("desktop: ", "the desktop did not start", 90)
            serial_login(g, "root", "root")
            g.expect("Login incorrect", "the old root password still works after a restart")
            serial_login(g, "alice", "alicepass2")
            g.expect("alice@bramble:~$ ", "alice's new password did not survive the restart")
            run(g, "cat hello.txt", "from root", "alice's file did not survive the restart")
            run(g, "logout", "bramble login: ", "alice could not log out")
            g.pump(None, 1.0)
            g.type("newroot99\n")
            g.expect("desktop: root logged in", "root could not log in on the desktop with the new password")
            checks += 3
            serial_login(g, "root", "newroot99")
            g.expect(PROMPT_ROOT, "root could not log in on the serial console")
            g.serial("poweroff\n")
            g.expect("Shutting down", "poweroff did not start")
            g.pump(None, 1.0)
        finally:
            g.close()
        accounts_on_card(tmp, sd)
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\nPASS: users: {checks} checks of adduser, deluser, passwd and users, accounts kept in bramble/accounts across a restart, desktop login with the new password, card clean in fsck_msdos")
    return 0


if __name__ == "__main__":
    sys.exit(main())
