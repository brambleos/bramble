import getpass
import os
import re
import secrets
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sha512crypt

WORDS = "abcdefghjkmnpqrstuvwxyz23456789"


def main():
    if len(sys.argv) < 3:
        print("usage: adduser.py ACCOUNTS NAME [--random]")
        return 1
    path, name = sys.argv[1], sys.argv[2]
    if not re.fullmatch(r"[a-z_][a-z0-9_-]{0,31}", name):
        print(f"{name!r} is not a valid user name: use lower-case letters, digits, - and _")
        return 1
    if "--random" in sys.argv or not sys.stdin.isatty():
        password = "-".join("".join(secrets.choice(WORDS) for _ in range(4)) for _ in range(4))
        shown = True
    else:
        password = getpass.getpass(f"Password for {name}: ")
        if len(password) < 8:
            print("Use at least 8 characters.")
            return 1
        if getpass.getpass("Again: ") != password:
            print("The passwords differ.")
            return 1
        shown = False

    source = path if os.path.exists(path) else os.path.join(os.path.dirname(os.path.abspath(__file__)), "default-accounts")
    with open(source) as f:
        lines = [l.rstrip("\n") for l in f if l.strip() and not l.startswith("#")]
    entries = {l.split(":", 1)[0]: l for l in lines if not l.startswith("#")}
    if name in entries:
        uid = int(entries[name].split(":")[2])
    elif name == "root":
        uid = 0
    else:
        uid = max([int(l.split(":")[2]) for l in entries.values()] + [999]) + 1
    home = "/root" if uid == 0 else f"/home/{name}"
    entry = f"{name}:{sha512crypt.new_hash(password)}:{uid}:{uid}:{name}:{home}:/bin/zsh"
    lines = [entry if l.split(":", 1)[0] == name else l for l in lines]
    if name not in entries:
        lines.append(entry)

    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{'Updated' if name in entries else 'Added'} {name} (uid {uid}) in {path}.")
    if shown:
        print(f"Password: {password}")
    print("Rebuild and copy the kernel to the SD card for the change to take effect.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
