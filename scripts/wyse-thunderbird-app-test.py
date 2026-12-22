#!/usr/bin/env python3
"""One Dell boot: is Thunderbird a proper app - does it do mail?

usage: python3 -I scripts/wyse-thunderbird-app-test.py --stick IMG --kernel IMG --cpio CPIO
                                                       --repo FOLDER --out DIR [--mem 2G]

The guest installs `thunderbird` with pkg from the signed repository in FOLDER, then a person's
steps are done with an emulated USB mouse and keyboard:

  1. the app is opened from the Launchpad and its window must carry its own name;
  2. a new account is set up in Thunderbird's own form, for a mail provider this script plays on
     the host (scripts/mailhost.py, invented data, TLS with an authority of this run that a
     Thunderbird policy file makes the guest trust);
  3. an HTML letter is read (its colour must be on the screen, and the provider must be told that
     it was seen), and a message with a file attached is written and sent; the host compares both;
  4. a letter that arrives meanwhile must be fetched without anybody asking;
  5. the window is closed with the desktop's red button, every process must go, and a second
     opening must come back to the same account without asking for the password;
  6. Firefox is installed next to it (the two ship the same libraries), nothing may be damaged,
     and a click on a link in a letter must open the page in Firefox.

Clicks go to places read off screenshots of the 1920x1200 screen; what decides a step is what the
host was asked for or a colour on the screen, not the click. Pictures and the serial log are in
--out. Run it inside a turn: vm-turn.py --limit 1800 -- python3 -I scripts/...
"""
import argparse
import email
import functools
import http.server
import os
import re
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True
import deskrig
import mailhost

ADDRESS, PASSWORD = "ada@bramble.test", "heron-42"      # invented, for this script's own server
TEAL = (0x2A, 0x9D, 0x8F)


def letter(n, sender, subject, kind, body):
    return (f"From: {sender}\nTo: Ada Example <{ADDRESS}>\nSubject: {subject}\nDate: Mon, 21 Dec 2026 {7 + n:02}:00:00 +0000\n"
            f"Message-ID: <{n}@bramble.test>\nMIME-Version: 1.0\nContent-Type: {kind}; charset=utf-8\n\n{body}\n").encode()


LETTERS = [letter(1, "Grace Example <grace@bramble.test>", "Lunch on Thursday", "text/plain", "Shall we say half past twelve?"),
           letter(2, "Bramble Post <post@bramble.test>", "Teal picture inside", "text/html",
                  '<h1>A letter with a colour</h1><div style="background:#2a9d8f;width:500px;height:200px">This box is teal.</div>')]
LINK = letter(3, "Grace Example <grace@bramble.test>", "A link for you", "text/plain", "See http://bramble.test/page today.")


class Files(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def main():
    p = argparse.ArgumentParser()
    for name in ("--stick", "--kernel", "--cpio", "--repo", "--out"):
        p.add_argument(name, required=True)
    p.add_argument("--mem", default="2G")
    a = p.parse_args()
    results = []

    def step(name, ok, why=""):
        results.append((name, bool(ok), why))
        print(f"{'     ' if ok else 'FAIL '}{name}: {why}", flush=True)

    files = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Files, directory=a.repo))
    threading.Thread(target=files.serve_forever, daemon=True).start()
    keys = tempfile.TemporaryDirectory(prefix="mailhost-")
    mail = mailhost.MailHost(ADDRESS, PASSWORD, LETTERS, keys.name)
    d = deskrig.Desk(a.stick, a.kernel, a.cpio, a.out, mem=a.mem)

    def asked(rx, frm=0, secs=60):
        """The host was asked for something, at the latest secs from now."""
        stop = time.monotonic() + secs
        while True:
            hit = [x for x in mail.asked[frm:] if re.search(rx, x)]
            if hit or time.monotonic() > stop:
                return hit
            d.pump(0.5)

    def colour(rgb, box, least, secs=60):
        stop = time.monotonic() + secs
        while True:
            got = d.find(d.shot(), rgb, box)[0]
            if got >= least or time.monotonic() > stop:
                return got
            d.pump(1)

    def launch(name, title):
        """Opens an app from the Launchpad; seconds from the click on its icon to its window."""
        names = [n.strip() for n in re.findall(r"desktop: dock has ([^\n]*)", d.text)[-1].split("|")]
        at = [int(v) for v in re.findall(r"desktop: dock at ([\d ]+)", d.text)[-1].split()]
        d.click(at[names.index("Launchpad")], at[-1], 2.5)
        d.type(name)
        d.pump(2)
        d.shot("launchpad-" + name)
        d.speed()
        frm, start = len(d.text), time.monotonic()
        d.click(335, 215, 0.1)
        m = d.window(title, frm, 240)
        secs = time.monotonic() - start
        for line in d.speed():
            print("    " + line, flush=True)
        return m, secs

    def used():
        return int(re.search(r"Mem:\s+\d+\s+(\d+)", d.ask("free -m"))[1])

    try:
        d.login()
        key = open(os.path.join(a.repo, "public.key")).read().strip()
        d.ask(f"pkg repo http://10.0.2.2:{files.server_address[1]}/ {key}")
        d.ask("pkg update", 300)
        out = d.ask("pkg install thunderbird 2>&1", 1500)
        step("install", d.rc == 0 and "Installed thunderbird " in out, out.strip().splitlines()[-1])
        out = d.ask("pkg verify 2>&1", 900)
        step("verify", " 0 damaged" in out, out.strip().splitlines()[-1])

        # The names of the provider this script plays, and trust in its authority.
        d.ask("echo '10.0.2.2 mail.bramble.test autoconfig.bramble.test bramble.test' >> /etc/hosts")
        d.ask("curl -sf -o /tmp/ca.pem http://10.0.2.2/ca.pem && mkdir -p /etc/thunderbird/policies && "
              """echo '{"policies":{"Certificates":{"Install":["/tmp/ca.pem"]}}}' > /etc/thunderbird/policies/policies.json""")
        step("test authority", d.rc == 0, "the guest has the policy file")
        d.ask("echo hello from bramble > ~/note.txt")

        before = used()
        m, secs = launch("thunderbird", "Thunderbird")
        step("window", True, f"{m.group(0).strip()}, {secs:.1f} s after the click, first start")
        d.pump(15)
        d.shot("account-setup")
        for y, text in ((511, "Ada Example"), (608, ADDRESS), (706, PASSWORD)):
            d.click(300, y)
            d.type(text)
        d.click(625, 830, 1)
        found = asked(r"^web .*config-v1.1.xml", 0, 60)
        d.pump(10)
        d.shot("account-found")
        d.click(625, 1002, 1)
        step("account", found and asked(r"^imap SELECT", 0, 60), f"asked for the settings {found[:1]}, then signed in over TLS and opened the inbox")
        d.pump(10)
        d.click(453, 1007, 1)
        d.pump(6)
        d.click(208, 289, 1)
        d.pump(5)
        d.click(562, 267, 1)
        teal = colour(TEAL, (838, 354, 1790, 1060), 3000)
        d.shot("letter")
        step("read", teal >= 3000 and asked(r"^imap STORE .*Seen"), f"{teal} samples of the letter's teal on the screen; the provider was told it was seen")

        # Write, attach, send.
        d.click(250, 193, 1)
        d.pump(8)
        d.type("grace@bramble.test")
        d.key("ret", 1)
        d.click(1030, 321)
        d.type("From the Dell")
        d.click(900, 700)
        d.type("Half past twelve is fine. A wrnog word.", 0.1)
        d.pump(3)
        d.key("ctrl-shift-a", 6)
        d.type("/root/note.txt")
        d.pump(2)
        d.shot("attach")
        d.key("ret", 4)
        d.shot("written")
        d.click(398, 160, 1)
        stop = time.monotonic() + 60
        while not mail.sent and time.monotonic() < stop:
            d.pump(1)
        got = email.message_from_bytes(mail.sent[0]) if mail.sent else None
        parts = [x for x in got.walk() if not x.is_multipart()] if got else []
        text = parts[0].get_payload(decode=True).decode().strip() if parts else ""
        note = [x.get_payload(decode=True) for x in parts if x.get_filename() == "note.txt"]
        step("send", got and got["Subject"] == "From the Dell" and "Half past twelve is fine." in text and note == [b"hello from bramble\n"],
             f"the host received {text!r} with note.txt holding {note}")
        d.pump(8)
        step("sent copy", len(mail.boxes["Sent"]) == 1, f"{len(mail.boxes['Sent'])} message in the provider's Sent folder")

        n = len(mail.asked)
        mail.add("INBOX", LINK, set())
        step("new mail", asked(r"^imap (UID )?FETCH .*BODY", n, 60), "a letter that arrived was fetched while nobody touched anything")
        d.pump(4)
        d.shot("new-mail")
        now = used()
        d.speed()
        d.pump(30)
        print("    with the window open and idle:")
        for line in d.speed():
            print("    " + line, flush=True)
        step("memory", now - before < 1200, f"{now - before} MiB more in use than before the start ({now} of {a.mem})")

        d.click(40, 80, 1)
        start = time.monotonic()
        while "thunderbird" in d.ask("ps -e") and time.monotonic() - start < 60:
            d.pump(1)
        step("close", "thunderbird" not in d.ask("ps -e"), f"no process left {time.monotonic() - start:.0f} s after the red button")

        n = len(mail.asked)
        m, secs = launch("thunderbird", "Thunderbird")
        step("second start", asked(r"^imap SELECT", n, 60), f"window {secs:.1f} s after the click, signed in again by itself")
        d.pump(5)
        d.shot("second-start")

        out = d.ask("pkg install firefox 2>&1", 1500)
        ok = d.rc == 0 and "Installed firefox " in out
        out = d.ask("pkg verify 2>&1", 900)
        step("beside Firefox", ok and " 0 damaged" in out, out.strip().splitlines()[-1])
        n = len(mail.asked)
        d.click(562, 267, 1)
        d.pump(6)
        d.shot("link")
        d.click(1000, 375, 1)
        step("link", asked(r"^web /page$", n, 120), "a click on a link in a letter loaded the page")
        d.pump(10)
        d.shot("link-in-firefox")
    except AssertionError as e:
        step("run", False, str(e))
        try:
            d.shot("failed")
            print(d.ask("dmesg 2>&1 | tail -25"))
        except AssertionError as e2:
            print(f"and the machine would not answer: {e2}")
    finally:
        d.stop()
        mail.stop()
        files.shutdown()
        keys.cleanup()
    bad = [n for n, ok, _ in results if not ok]
    print(f"\n{len(results) - len(bad)} of {len(results)} right" + (f"; WRONG: {', '.join(bad)}" if bad else "") + f"; pictures and the serial log in {a.out}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
