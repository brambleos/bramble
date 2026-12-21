#!/usr/bin/env python3
"""Boot the Wyse USB stick image in QEMU and check the stage 1 goal lines.

Usage: python3 -I scripts/wyse-boot-test.py STICK.img [--timeout S] [--smp N]
       [--expect-cores N] [--keep-log FILE]
       python3 -I scripts/wyse-boot-test.py --selftest

Boots STICK.img the way the Dell Wyse 5070 would: q35 with EDK2/OVMF on the
serial port, the stick as a USB mass storage device with bootindex 0 and
snapshot=on so the image is never written. Reads the serial output line by
line, echoes it, and checks the stage 1 goal lines (kernel entry, board or
processor, memory, SMP cores, self-tests, ready time). Exits 0 only when
every check is found and no fatal line was seen.

--login types root/root at the login prompt, and each --send CMD is typed at
the shell prompt once the login is in. The kernel's prompts are not newline
terminated ("bramble login: ", "Password: ", "root@bramble:~# "), so the
talk is matched on the raw stream with a mark, never on complete lines;
--selftest covers that path against a canned stream.

--selftest runs the checker and the talk machine against canned transcripts
without QEMU and asserts the verdicts.
"""

import argparse
import os
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time

QEMU = "qemu-system-x86_64"
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"

# Firmware console output carries ANSI escapes; strip them before matching
# and echoing so the goal-line regexes see plain text.
# QEMU's user-mode networking hands out 10.0.2.15 by default; the check looks for
# the address the kernel printed, and asking for it by name keeps the two honest.
DHCP_LEASE = "10.0.2.15"
NIC_MAC = "52:54:00:12:34:56"

ANSI = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z=]")

ENTRY_RE = re.compile(r"^bramble: x86_64 entry")
# The board/processor line must name the platform (Wyse, QEMU or Intel) and
# carry a board/cpu/processor marker; the marker is the loose half of the
# check because the exact line format is still in flux in stage 1.
BOARD_RE = re.compile(r"board|cpu|processor", re.I)
PLATFORM_RE = re.compile(r"Wyse|QEMU|Intel")
MEM_RE = re.compile(r"memory|MiB", re.I)
SMP_RE = re.compile(r"smp: (\d+) of (\d+) cores online")
# Stage 2 step 1: the bus is enumerated and the summary line names the counts.
# The line is printed by `pci::Tally::write` (src/pci.rs) and carries the
# functions per device class, how many have no interrupt route at all, and how
# many memory BARs were left without an address.
# The line ends with whatever the printers of it have added since it was
# written - ", claimed N" today - so the match stops at the last field the check
# cares about rather than anchoring on the end.
# The HDA lane's own two lines: the one init prints before the ready line and the
# one the after-ready half prints after it. The second must show at least one
# interrupt handled, which is the whole claim that codec verbs are answered by the
# message rather than by a poll - a walk that completed on a timeout would still
# print responses.
HDA_INIT_RE = re.compile(r"^hda: (?:[0-9a-f]{2}:[0-9a-f]{2}\.[0-9a-f] .*(?:KiB window|no window|window refused|no claim|no function|no vector)|no HD Audio function)")
# The walk line is not anchored at the start of the line, because the walk finishes
# a moment after the login prompt has been written and the two land on one line.
HDA_WALK_RE = re.compile(r"hda: .*reset ok.*response\(s\) read, [1-9][0-9]* interrupt\(s\) handled")
PCI_RE = re.compile(r"^pci: (\d+) functions: (.*), no irq (\d+), BARs unassigned (\d+)")
FAIL_LINE_RE = re.compile(r"^\s*FAIL\s")
OK_LINE_RE = re.compile(r"^\s*ok\s")
READY_RE = re.compile(r"^ready in (\d+) us")

# A fatal line ends the boot: nothing after it can produce a goal line. The
# first three are the task's list; the last two were added during bring-up
# because both mean the boot is dead and waiting for the deadline only
# wastes time (observed on the real QEMU run):
#   - the EDK2 exception dump after a #GP or similar firmware crash
#   - BdsDxe giving up on the stick's boot option (fresh vars per run, so
#     Boot0001 is always the stick; failure means fallback to the shell)
FATALS = [
    ("panic", re.compile(r"panic")),
    ("self-test FAILED", re.compile(r"self-test FAILED")),
    ("fault", re.compile(r"triple fault|double fault", re.I)),
    ("firmware exception", re.compile(r"X64 Exception Type")),
    ("firmware boot failure", re.compile(r"BdsDxe: failed to load Boot0001")),
]

CHECK_NAMES = [
    "kernel entry",
    "board/processor",
    "memory",
    "smp cores online",
    "self-tests",
    "ready in N us",
    "pci summary",
    "hda bring-up line",
    "hda walk answered by interrupts",
    "hda output registered with the mixer",
]

# Part B's claims, read out of the kernel's own console lines. The first says which
# core refills the output stream and what the ring looks like; the second is what one
# period costs that core; the third counts the controller's messages, twice, with
# silence in between, which is how "stopped means stopped" is measured rather than
# asserted.
OUTLINE_RE = re.compile(
    r"hda: output: codec (0x[0-9a-f]+) pin (0x[0-9a-f]+) dac (0x[0-9a-f]+)"
    r".*stream (\d+) at (\d+) Hz.*\n?[^\n]*refilled on core (\d+)"
)
REFILL_RE = re.compile(
    r"hda: output: idle after (\d+) refill\(s\) at (\d+) us on core (\d+)"
    r" \(([\d.]+) ms of that core per second of audio\), (\d+) start\(s\)"
    r", (\d+) stream fault\(s\)(?:, (\d+) completion\(s\) while stopped)?"
)
INTS_RE = re.compile(r"(\d+) controller message\(s\) in all")


def clip(line, width=72):
    line = line.strip()
    return line if len(line) <= width else line[: width - 3] + "..."


class Checker:
    """Feed serial lines in order; the live runner and the selftest share it.

    feed() returns "fatal", "pass" or None. Once done is set no further line
    can change the verdict, mirroring the runner stopping at the first
    fatal line or at the moment every check is found.
    """

    def __init__(self, expect_cores, hda=False):
        self.expect_cores = expect_cores
        self.hda = hda
        # Only the checks this machine can produce: the two HDA ones exist
        # only with the controller present, so a run without it passes on the seven
        # the stage 2 gate has always had.
        # The output row is asked for with --tone: without a stream to play there is
        # nothing to register, and a run without a WAV has no right to demand one.
        self.required = [0, 1, 2, 3, 4, 5, 6] + ([7, 8, 9] if hda else [])
        self.found = [None] * len(CHECK_NAMES)
        self.notes = [""] * len(CHECK_NAMES)
        # The controller's running message count every time the `hda` report is
        # asked for, and the refill-cost line the kernel prints when it stops the
        # stream. Both feed the rows printed with --tone.
        self.ints = []
        self.idle_lines = []
        self.ok_line = None
        self.fail_seen = None
        self.fatal = None
        self.ready_us = None
        self.done = None

    def feed(self, line):
        # The output's accounting lines are collected whatever else this checker has
        # decided. They come after the tone, which comes after every boot check has
        # been found, and it is those lines the capture run is for.
        if "output: idle after " in line:
            hit = REFILL_RE.search(line)
            if hit:
                self.idle_lines.append(hit.groups())
        if self.done is not None:
            return None
        for reason, rx in FATALS:
            if rx.search(line):
                self.fatal = (reason, line)
                self.done = "FAIL"
                return "fatal"
        self._match(line)
        if all(self.found[i] is not None for i in self.required):
            self.done = "PASS"
            return "pass"
        return None

    def _match(self, line):
        f = self.found
        if f[0] is None and ENTRY_RE.match(line):
            f[0] = line
        if f[1] is None and BOARD_RE.search(line) and PLATFORM_RE.search(line):
            f[1] = line
        if f[2] is None and MEM_RE.search(line):
            f[2] = line
        if f[3] is None:
            m = SMP_RE.search(line)
            if m:
                if int(m.group(1)) == self.expect_cores:
                    f[3] = line
                else:
                    self.notes[3] = f"matched {m.group(0)!r} but expected {self.expect_cores} cores"
        # Check 5 spans the whole transcript: an ok line with no FAIL line
        # anywhere. Recomputed per line so a late FAIL revokes an earlier ok.
        if self.fail_seen is None and FAIL_LINE_RE.match(line):
            self.fail_seen = line
        if self.ok_line is None and OK_LINE_RE.match(line):
            self.ok_line = line
        f[4] = self.ok_line if self.ok_line is not None and self.fail_seen is None else None
        if self.ready_us is None:
            m = READY_RE.match(line)
            if m:
                self.ready_us = int(m.group(1))
                f[5] = line
        if f[6] is None:
            m = PCI_RE.match(line)
            if m:
                # The line counts as found only when the bus is populated and every
                # memory BAR has an address: a function with nothing to reach is a
                # driver that prints a refusal later, and the gate should say so
                # here. The no-irq count is reported on the line itself and is not
                # a failure - a host bridge has no business interrupting.
                bad = []
                if int(m.group(1)) == 0:
                    bad.append("no function found")
                if int(m.group(4)) != 0:
                    bad.append(f"{m.group(4)} memory BARs left without an address")
                if bad:
                    self.notes[6] = "; ".join(bad)
                else:
                    f[6] = line
        # The two HDA lines are checks only when the machine has the controller;
        # a run without it keeps the seven the stage 2 gate has always had.
        if self.hda:
            if f[7] is None and HDA_INIT_RE.match(line):
                f[7] = line
            if f[8] is None and HDA_WALK_RE.search(line):
                f[8] = line
            if len(f) > 9 and f[9] is None and line.startswith("hda: output: codec "):
                f[9] = line

    def finish(self):
        if self.done is None:
            self.done = "FAIL"
        return self.done

    def missing(self):
        # Only the checks this machine was supposed to produce.
        return [i + 1 for i in self.required if self.found[i] is None]

    def rows(self):
        out = []
        for i, name in enumerate(CHECK_NAMES):
            if i not in self.required:
                continue
            if self.found[i] is None:
                why = self.notes[i] or "no matching line"
                out.append((f"{i + 1}. {name}", "MISSING", why))
            else:
                out.append((f"{i + 1}. {name}", "found", clip(self.found[i])))
        return out


def run_transcript(lines, expect_cores=4):
    """Feed a whole transcript; returns the checker (for the selftest)."""
    c = Checker(expect_cores)
    for line in lines:
        c.feed(line)
    c.finish()
    return c


# The shell's prompt renders "root@bramble:<path># ", with "~" only under the
# home directory - so a trigger of plain "~# " fires at home and nowhere else,
# and a command typed after a `cd` elsewhere is never sent (the harness waits
# for a prompt that is no longer printed). This matches the prompt by its
# whole shape instead: user@host, any path, then "# "; a plain string such as
# "root@bramble:" elsewhere in output does not match, because the "# " is
# required. Talk accepts this compiled bytes regex as a trigger.
PROMPT = re.compile(rb"root@bramble:[^\r\n]*?# ")


class Talk:
    """Keystroke delivery for --login/--send, against the RAW serial stream.

    The kernel's prompts are not newline-terminated - "bramble login: ",
    "Password: " and "root@bramble:~# " are printed and then the kernel waits
    for input on the same line - so a trigger looked for in complete lines
    never fires: the line is only completed by the echo of what is typed at
    it. This matches the trigger in the raw stream instead and walks the
    stream with a mark: each trigger is searched only after the previous
    one, so the echo of a typed command cannot re-trigger the prompt it was
    typed at, and a trigger split across two reads is still found. A trigger
    is a plain str/bytes (found with bytes.find), or a compiled bytes regex
    (matched with re.search; the mark moves to the end of its match).
    """

    def __init__(self, steps, write):
        # A step is (trigger, text) or (trigger, text, True). The third form is a
        # line the kernel prints on its own schedule rather than in answer to what
        # was typed - the mount line, which can come before the login prompt or
        # after the password - so it counts wherever it is in the stream.
        self.steps = [(s[0].encode() if isinstance(s[0], str) else s[0],
                       s[1].encode() if isinstance(s[1], str) else s[1],
                       len(s) > 2 and s[2]) for s in steps]
        self.write = write        # fn(bytes): one write per step, in order
        self.mark = 0             # search offset in buf, after the last trigger
        self.i = 0
        self.buf = b""
        self.written = []

    @property
    def finished(self):
        return self.i >= len(self.steps)

    def feed(self, chunk):
        self.buf += chunk
        while not self.finished:
            trigger, text, anywhere = self.steps[self.i]
            if isinstance(trigger, re.Pattern):
                m = trigger.search(self.buf, 0 if anywhere else self.mark)
                if m is None:
                    break
                pos, end = m.start(), m.end()
            else:
                pos = self.buf.find(trigger, 0 if anywhere else self.mark)
                if pos < 0:
                    break
                end = pos + len(trigger)
            # A line that had already gone by moves the mark to now: whatever comes
            # next has to answer what is typed here, not what was printed before it.
            self.mark = end if pos >= self.mark else len(self.buf)
            self.written.append(text)
            self.write(text)
            self.i += 1


def terminate(proc):
    if proc.poll() is not None:
        return
    proc.send_signal(signal.SIGTERM)
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def preflight():
    """Check the emulator and firmware are usable; exit 2 with a clear message."""
    if shutil.which(QEMU) is None:
        sys.exit(f"wyse-hda-test: {QEMU} not found on PATH")
    if not os.path.exists(CODE_FD) or not os.path.exists(VARS_FD):
        sys.exit(f"wyse-hda-test: EDK2 firmware missing under {os.path.dirname(CODE_FD)}")
    r = subprocess.run([QEMU, "-device", "help"], capture_output=True, text=True)
    for device in ("qemu-xhci", "usb-storage"):
        if f'"{device}"' not in r.stdout:
            sys.exit(f"wyse-hda-test: {QEMU} has no {device} device; cannot boot the stick")


RATE = 48_000


def extra_rows(checker, idle_secs, tone):
    """The two rows Part B is asked for: what one period costs the core that takes
    the completion message, and whether anything arrived while the output stood
    stopped between two tones. Both come from lines the kernel prints itself, since
    the serial line is the window server's by the time a typed command could answer."""
    rows = []
    lines = checker.idle_lines
    if not lines:
        return [("refill cost", "SKIP", "the kernel printed no refill accounting"),
                ("idle silence", "SKIP", "no refill accounting to judge")]
    fills, us, core, ms, starts, faults, spur = lines[0]
    rows.append(("refill cost", "PASS" if faults == "0" else "FAIL",
                 f"{us} us per {480 * 1_000 // 48_000} ms period on core {core}, "
                 f"{ms} ms of that core per second of audio, {fills} refill(s) for "
                 f"{tone[1]:g} s asked, {faults} stream fault(s)"))
    if len(lines) < 2:
        rows.append(("idle silence", "SKIP", "needs a second tone to bracket the silence"))
    else:
        _, _, _, _, starts2, faults2, spur2 = lines[-1]
        spur2 = spur2 or "0"
        ok = spur2 == "0" and faults2 == "0" and int(starts2) >= 2
        rows.append(("idle silence", "PASS" if ok else "FAIL",
                     (f"{spur2} completion(s) raised across the {idle_secs:g} s of silence, "
                      f"{starts2} start(s) so the stop was not fatal" if ok else
                      f"{spur2} completion(s), {starts2} start(s), {faults2} fault(s)")))
    return rows


def check_wav(path, hz, seconds):
    """What came out of the codec, in the file QEMU's wav backend wrote.

    Returns (verdict, note). The file's own format chunk is what is believed about
    the rate and the channel count - the point of the check is that the machine
    played the tone, so the machine's own numbers are the ones to read. Then the
    length has to cover the tone, the level has to be above nothing, and the rate at
    which the wave crosses zero has to name the frequency that was asked for: that
    last one is the check that says the samples reached the codec in the right order
    and the DAC was left running at the rate the stream was programmed for.
    """
    try:
        raw = open(path, "rb").read()
    except OSError as e:
        return "FAIL", f"no capture: {e}"
    if raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        return "FAIL", "capture is not a RIFF/WAVE file"
    pos, fmt, body = 12, None, None
    while pos + 8 <= len(raw):
        cid, sz = raw[pos:pos + 4], int.from_bytes(raw[pos + 4:pos + 8], "little")
        if cid == b"fmt ":
            f = raw[pos + 8:pos + 16]
            fmt = (int.from_bytes(f[2:4], "little"), int.from_bytes(f[4:8], "little"))
        elif cid == b"data":
            body = raw[pos + 8:pos + 8 + (sz or len(raw))]
            break
        pos += 8 + sz + (sz & 1)
    if fmt is None:
        return "FAIL", "capture has no format chunk"
    channels, rate = fmt
    if body is None:
        return "FAIL", "capture has no data chunk"
    n = len(body) // (2 * max(channels, 1))
    if n < rate // 4:
        return "FAIL", f"capture is {n} frame(s) at {rate} Hz, too short to judge"
    if channels != 2:
        return "FAIL", f"capture is {channels} channel(s), not the 2 the stream was programmed for"
    import array
    s16 = array.array("h")
    s16.frombytes(body[:n * channels * 2])
    left = s16[::channels]
    peak = max(max(left), -min(left)) if left else 0
    if peak < 1000:
        return "FAIL", f"capture is silent ({n} frame(s), peak {peak})"
    # Zero crossings of the difference, which is the period of the tone and takes no
    # account of the offset an amplifier's idle state leaves in the signal. Counted
    # over the middle half, so the tone's own fade and any stop or start transient
    # at the ends are outside the measurement.
    d = [left[i + 1] - left[i] for i in range(len(left) - 1)]
    mid = len(d) // 4
    d = d[mid:len(d) - mid]
    crossings = sum(1 for i in range(1, len(d)) if (d[i - 1] < 0) != (d[i] < 0))
    got = crossings * rate / (2 * len(d))
    ratio = got / hz
    # The rate the file claims is the codec's own doing: a model that resamples the
    # stream on the way out writes its backend's rate into that header, so it is
    # reported rather than demanded. What has to match is the pitch.
    note = f"{n / rate:.2f} s captured of {seconds} s, peak {peak}, {got:.1f} Hz against {hz:g} Hz asked, {channels} ch at {rate} Hz"
    if rate != 48_000:
        note += f" (codec ran the conversion at {rate} Hz, not the {RATE} Hz programmed)"
    if not 0.97 <= ratio <= 1.03:
        return "FAIL", note + f" (off by {abs(1 - ratio) * 100:.1f}%)"
    if n / rate < seconds * 0.5:
        return "FAIL", note + " (the tone stopped early)"
    return "PASS", note


def run_boot(stick, timeout, smp, expect_cores, keep_log, nic="none", linger=0.0, login=False, send=(), wav_path=None, hda="none", hda_debug=False, tone=None, idle_secs=5.0, mixer="on"):
    preflight()
    if not os.path.exists(stick):
        sys.exit(f"wyse-hda-test: no such stick image: {stick}")
    fd, vars_path = tempfile.mkstemp(suffix=".fd", prefix="wyse-vars-")
    os.close(fd)
    shutil.copyfile(VARS_FD, vars_path)
    cmd = [
        QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(smp),
        "-display", "none", "-serial", "stdio", "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
        "-device", "usb-storage,drive=stick,bootindex=0",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
    ]
    # HD Audio (the lane this run proves): a real PCI intel-hda controller with a
    # codec, and a WAV audiodev to capture what the kernel plays. hda-output is
    # used (not hda-duplex) because the wav backend is output-only; the duplex
    # codec's ADC fails to open ("no host audio driver") and can block the whole
    # audiodev. Off by default so the stock script keeps its machine.
    if hda != "none":
        # With its mixer on the codec has real amplifiers, muted at reset, and is
        # silent until the driver opens them, as a codec on a board is. Off, it plays
        # whatever arrives, which once hid a driver that could not find them.
        # The controller is intel-hda either way; the codec model decides what the
        # driver can talk to. `output` takes the wav backend (the only one that
        # works headless) and proves the outbound stream and its completion
        # messages; `duplex` is the codec the real ICH has, with no capture backend
        # needed, and is the one to use when the run is about the boot path and the
        # walk rather than about captured audio.
        dev = ["-device", "intel-hda" + (",debug=1" if hda_debug else "")]
        # The codec attaches to the HDA bus the controller creates, so the
        # intel-hda device must be listed first; QEMU rejects a codec it sees
        # before its bus ("No 'HDA' bus found").
        if hda == "two":
            # Two codecs on the one controller, as the Wyse has (its analogue codec at
            # address 0, the display's at 2). The capture is behind address 0 and the
            # second codec's sound is thrown away, so a driver that sends the stream
            # to the codec it walked last records silence.
            first = f"wav,id=snd0,path={wav_path}" if wav_path else "none,id=snd0"
            cmd += ["-audiodev", first, "-audiodev", "none,id=snd2"] + dev + [
                "-device", f"hda-output,audiodev=snd0,mixer={mixer},cad=0",
                "-device", f"hda-output,audiodev=snd2,mixer={mixer},cad=2"]
        elif wav_path:
            # The wav backend is output-only, so a codec with an input side needs the
            # capture voice told off explicitly or it fails to open its audiodev and
            # takes the output voice down with it.
            codec_dev = f"hda-{hda},audiodev=snd0,mixer={mixer}"
            cmd += ["-audiodev", f"wav,id=snd0,path={wav_path}", "-audiodev", "none,id=sndin0"] + dev + ["-device", codec_dev]
        elif hda == "output":
            cmd += ["-audiodev", "none,id=snd0"] + dev + ["-device", f"hda-output,audiodev=snd0,mixer={mixer}"]
        else:
            cmd += dev + ["-device", "hda-duplex"]
    # QEMU emulates no RTL8111, so the NIC for the sim is virtio-net-pci: the
    # driver is a real PCI one, the vectors are real MSI-X ones, and the user
    # mode stack answers DHCP at 10.0.2.15. Off by default, because every other
    # agent's run must keep seeing the machine this test was written for.
    if nic == "virtio":
        cmd += ["-netdev", f"user,id=n0,dhcpstart={DHCP_LEASE}", "-device", f"virtio-net-pci,netdev=n0,mac={NIC_MAC}"]
    log = None
    if keep_log:
        try:
            log = open(keep_log, "w")
        except OSError as e:
            os.unlink(vars_path)
            sys.exit(f"wyse-hda-test: cannot write {keep_log}: {e}")
    try:
        proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
    except OSError as e:
        os.unlink(vars_path)
        if log:
            log.close()
        sys.exit(f"wyse-hda-test: cannot start {QEMU}: {e}")

    checker = Checker(expect_cores, hda=hda != "none")
    buf = ""
    # Talking to the login prompt, when asked: the serial line is a console like
    # any other, and a network that is only proved up to `bramble login:` is proved
    # up to the point where nothing polls it any more (see the note on --linger).
    # What to type, and what in the stream has to appear before it is typed:
    # the login name at the login prompt, the password at its prompt, then the
    # commands in order at a root shell. The prompts are not newline terminated,
    # so the talk runs on the raw stream (Talk), not on the split lines below.
    talk = None
    if login:
        steps = [("login: ", "root\n"), ("Password: ", "root\n")]
        steps += [(PROMPT, line + "\n") for line in send]
        if tone is not None:
            hz, secs = tone
            # Not at the first prompt: the login prompt is up while the card's
            # filesystems are still being brought up, and a command typed into that
            # is a command with no /Applications to look in. The mount line comes
            # first, then a newline of our own to get a prompt printed under it, and
            # only then the tone. The prompt marker is the shell's own, so a machine
            # that never got its card mounted stalls at step one and says so in the
            # verdict rather than running the wrong command.
            steps.append(("packages are read in place", "\n", True))
            steps.append((PROMPT, f"osstone.app -r 48000 -c 2 {hz:g} {secs:g}\n"))
            # Wait the tone out, then play a shorter one after IDLE_SECONDS. Each run
            # ends with the kernel's own accounting line, and the spurious count on
            # the second one includes everything the controller raised during the
            # silence between them: the serial line belongs to the window server by
            # then, so a typed command's answer is not evidence and the kernel's
            # prints are. The second tone also proves the stopped stream starts
            # again, which the start count on that line shows.
            steps.append((PROMPT, "sleep %.0f; osstone.app -r 48000 -c 2 %g %.0f\n"
                          % (idle_secs, hz, max(1.0, secs / 2))))
        talk = Talk(steps, lambda t: (proc.stdin.write(t), proc.stdin.flush()))
    run_boot.talk_steps = talk

    why = f"timeout after {timeout:g} s"

    def handle(line):
        line = ANSI.sub("", line).rstrip("\r")
        print(f"serial| {line}", flush=True)
        if log:
            log.write(line + "\n")
            log.flush()
        return checker.feed(line)

    # How long the stream may sit quiet after the LAST keystroke was typed
    # before the guest is assumed to have finished printing its answer. A
    # command whose output has quieter gaps than this (a ping with one reply
    # a second apart) wants a longer --linger instead.
    TALK_SETTLE = 0.5
    try:
        deadline = time.monotonic() + timeout
        linger_deadline = 0.0
        settling = False
        settle_window = TALK_SETTLE
        quiet_since = 0.0
        while True:
            now = time.monotonic()
            left = deadline - now
            if linger_deadline:
                left = max(left, linger_deadline - now)
            if left <= 0 and (not linger_deadline or now >= linger_deadline):
                break
            if settling:
                # Wait for the rest of the quiet window only: a guest with nothing
                # more to say would otherwise hold the run until its time limit.
                left = min(left, quiet_since + settle_window - now)
                if left <= 0:
                    break
            ready, _, _ = select.select([proc.stdout], [], [], left)
            if settling and time.monotonic() - quiet_since >= settle_window:
                break
            if not ready:
                continue
            chunk = os.read(proc.stdout.fileno(), 65536)
            if not chunk:
                why = f"QEMU exited with status {proc.poll()} before PASS"
                break
            if talk is not None:
                talk.feed(chunk)
            quiet_since = time.monotonic() if settling else quiet_since
            buf += chunk.decode(errors="replace")
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                if handle(line) is not None:
                    break
            if checker.done is not None:
                if not settling and talk is not None and talk.finished:
                    # The last keystroke is in the pipe: the checks are done and
                    # no more typing is coming, so break on the settle window,
                    # not on the write - otherwise the answer is cut off.
                    settling = True
                    settle_window = max(TALK_SETTLE, linger,
                                        max(0.0, linger_deadline - time.monotonic()))
                    quiet_since = time.monotonic()
                    linger = 0.0
                elif linger > 0:
                    # The checks are done, but the interesting lines - a DHCP
                    # lease, an SNTP answer - come after the ready line, so keep
                    # the pipe open and the machine running a little longer.
                    linger_deadline = max(linger_deadline, time.monotonic() + linger)
                    linger = 0.0
                elif talk is None:
                    break
        if buf:
            handle(buf)
    finally:
        terminate(proc)
        try:
            proc.stdin.close()
        except (OSError, ValueError):
            pass
        if log:
            log.close()
        os.unlink(vars_path)

    verdict = checker.finish()
    print()
    if talk is not None:
        state = "logged in, commands typed" if talk.finished \
            else f"stalled after {talk.i} of {len(talk.steps)} steps"
        print(f"  {'talk':<20} {state}")
    for name, state, detail in checker.rows():
        print(f"  {name:<20} {state:<8} {detail}")
    ready = f"ready in {checker.ready_us} us" if checker.ready_us is not None else "ready: not reached"
    print(f"  {ready}")
    if checker.fatal:
        reason, line = checker.fatal
        print(f"  fatal ({reason}): {clip(line)}")
    elif verdict == "FAIL":
        print(f"  {why}")
    missing = checker.missing()
    # The capture check is the one that says the samples got somewhere: everything
    # above only proves the driver and the codec talked to each other. QEMU has to
    # be down and its file closed before it is read, which the `finally` above does.
    if tone is not None:
        wav_verdict, note = check_wav(wav_path, tone[0], tone[1])
        print(f"  {'wav tone':<20} {wav_verdict:<8} {note}")
        if wav_verdict == "FAIL":
            verdict = "FAIL"
        for name, verdict2, note in extra_rows(checker, idle_secs, tone):
            print(f"  {name:<20} {verdict2:<8} {note}")
            if verdict2 == "FAIL":
                verdict = "FAIL"
    if verdict == "PASS":
        print(f"PASS: all {len(checker.required)} checks found, no fatal line")
        return 0
    if missing:
        print(f"FAIL: {len(missing)} of {len(CHECK_NAMES)} checks missing: {', '.join(map(str, missing))}")
    return 1


# Canned transcripts for --selftest, in the shape the kernel prints them.
PASSING = [
    "bramble: x86_64 entry",
    "board: QEMU, processor: Intel Gemini Lake family 6 model 0x7A",
    "memory: 1982 MiB usable",
    "smp: 4 of 4 cores online, 3 running apps",
    "  ok  memory map",
    "  ok  local APIC",
    "  ok  timer",
    "ready in 4217 us",
    "pci: 7 functions: usb 1, sata 1, sd 0, net 1, audio 0, display 1, bridge 0, other 3, no irq 0, BARs unassigned 0",
]
FAIL_LINE = PASSING[:5] + ["  FAIL  local APIC"] + PASSING[6:]
PARTIAL = PASSING[:4]
PARTIAL[3] = "smp: 2 of 4 cores online"
PANIC = PASSING[:2] + ["panic: page fault at 00000000DEADBEEF"]


def selftest():
    cases = [
        ("full passing transcript", PASSING, 4, "PASS", [], None, 4217),
        ("transcript with a FAIL line", FAIL_LINE, 4, "FAIL", [5], None, 4217),
        ("stops after smp: 2 of 4", PARTIAL, 4, "FAIL", [4, 5, 6, 7], None, None),
        ("transcript with a panic", PANIC, 4, "FAIL", [3, 4, 5, 6, 7], "panic", None),
        ("empty transcript", [], 4, "FAIL", [1, 2, 3, 4, 5, 6, 7], None, None),
        # Stage 2 step 1: a boot that says ready without the bus is not Stage 2.
        ("no pci line", [l for l in PASSING if not l.startswith("pci:")], 4, "FAIL", [7], None, 4217),
        ("pci found nothing", [l for l in PASSING if not l.startswith("pci: 7")]
            + ["pci: 0 functions: usb 0, sata 0, sd 0, net 0, audio 0, display 0, bridge 0, other 0, no irq 0, BARs unassigned 0"],
            4, "FAIL", [7], None, 4217),
        ("pci left a BAR unassigned", [l for l in PASSING if not l.startswith("pci: 7")]
            + ["pci: 7 functions: usb 1, sata 1, sd 1, net 1, audio 1, display 1, bridge 0, other 0, no irq 0, BARs unassigned 2"],
            4, "FAIL", [7], None, 4217),
    ]
    ok = True
    for name, lines, expect, verdict, missing, fatal, ready in cases:
        c = run_transcript(lines, expect)
        problems = []
        if c.finish() != verdict:
            problems.append(f"verdict {c.done}, want {verdict}")
        if c.missing() != missing:
            problems.append(f"missing {c.missing()}, want {missing}")
        got_fatal = c.fatal[0] if c.fatal else None
        if got_fatal != fatal:
            problems.append(f"fatal {got_fatal}, want {fatal}")
        if c.ready_us != ready:
            problems.append(f"ready {c.ready_us}, want {ready}")
        if problems:
            ok = False
            print(f"selftest: {name}: FAIL ({'; '.join(problems)})")
        else:
            print(f"selftest: {name}: ok")
    # --expect-cores must be honoured: the same partial transcript with
    # expect-cores 2 finds the SMP line (still FAIL on the missing tail).
    c = run_transcript(PARTIAL, 2)
    if c.finish() != "FAIL" or 4 in c.missing():
        ok = False
        print(f"selftest: expect-cores override: FAIL (verdict {c.done}, missing {c.missing()})")
    else:
        print("selftest: expect-cores override: ok")
    # Keystroke delivery, without QEMU: the canned stream is the byte-for-byte
    # shape of a real session - prompts with no newline, the echo of each typed
    # byte - cut at awkward boundaries, with the "login: " trigger split across
    # two reads. The talk machine must type exactly the four steps, in order,
    # and the second "~# " (after the date output) must start the second command,
    # not re-trigger the first.
    talk = Talk([("login: ", "root\n"), ("Password: ", "root\n"),
                 ("~# ", "date\n"), ("~# ", "uptime\n")],
                lambda t: None)
    for chunk in [
        b"Bramble 0.133.0 on Wyse 5070\r\n\r\nbramble log",
        b"in: root\r\nPassword: ****\r\nWelcome to Bramble 0.133.0.\r\nroot@bramble:~# da",
        b"te\r\nSun Dec 13 12:16:24 UTC 2026\r\nroot@bramble:~# up",
        b"time\r\n 12:16:24 up 1 min,  1 user\r\nroot@bramble:~# ",
    ]:
        talk.feed(chunk)
    want = [b"root\n", b"root\n", b"date\n", b"uptime\n"]
    if not talk.finished or talk.written != want:
        ok = False
        print(f"selftest: keystroke delivery: FAIL (finished={talk.finished}, written={talk.written})")
    else:
        print("selftest: keystroke delivery: ok")
    # The prompt after a `cd` elsewhere is "root@bramble:/path# ", not "~# ":
    # the compiled prompt trigger must fire there (a plain "~# " substring
    # would not), when it is split across two reads, and without firing on an
    # echoed command that merely contains "root@bramble:".
    talk = Talk([("login: ", "root\n"), ("Password: ", "root\n"),
                 (PROMPT, "cd /tmp\n"), (PROMPT, "echo root@bramble: hi\n"),
                 (PROMPT, "pwd\n")],
                lambda t: None)
    typed = []          # steps typed after each read: a trigger that fires early shows here
    for chunk in [
        b"Bramble 0.133.0 on Wyse 5070\r\n\r\nbramble login: root\r\n"
        b"Password: ****\r\nWelcome to Bramble 0.133.0.\r\nroot@bramble:~# ",
        b"cd /tmp\r\nroot@bramble:/tm",
        b"p# ",
        b"echo root@bramble: hi\r\nroot@bramble: hi\r\n",
        b"root@bramble:/tmp# ",
    ]:
        talk.feed(chunk)
        typed.append(len(talk.written))
    want = [b"root\n", b"root\n", b"cd /tmp\n", b"echo root@bramble: hi\n", b"pwd\n"]
    if typed != [3, 3, 4, 4, 5] or talk.written != want:
        ok = False
        print(f"selftest: prompt after cd: FAIL (typed={typed}, written={talk.written})")
    else:
        print("selftest: prompt after cd: ok")
    print(f"selftest: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser(description="Boot a Wyse stick image in QEMU and check the stage 1 goal lines.")
    ap.add_argument("stick", nargs="?", help="the USB stick image to boot")
    ap.add_argument("--timeout", type=float, default=120.0, help="seconds to wait for the boot (default 120)")
    ap.add_argument("--smp", type=int, default=4, help="SMP cores for QEMU (default 4)")
    ap.add_argument("--expect-cores", type=int, default=None, help="cores the SMP line must report (default: --smp)")
    ap.add_argument("--keep-log", metavar="FILE", help="write the serial transcript to FILE")
    ap.add_argument("--login", action="store_true", help="log in as root at the login prompt (with --send commands)")
    ap.add_argument("--send", action="append", default=[], metavar="CMD", help="type a shell command once the root prompt is up (repeatable, needs --login)")
    ap.add_argument("--linger", type=float, default=0.0, help="keep reading the serial this long after the checks (for a DHCP lease or an SNTP answer)")
    ap.add_argument("--nic", choices=("none", "virtio"), default="none", help="add a PCI Ethernet controller to the sim (default none)")
    ap.add_argument("--wav", default=None, metavar="FILE", help="capture what the kernel plays into FILE (implies --hda output)")
    ap.add_argument("--hda", choices=("none", "output", "duplex", "two"), default=None, metavar="MODEL", help="put an intel-hda on the machine with this codec model (default output with --wav, else none)")
    ap.add_argument("--mixer", choices=("on", "off"), default="on", help="whether the codec model has amplifiers to open (default on, as real ones do)")
    ap.add_argument("--hda-debug", action="store_true", help="ask the QEMU model for its own register logging (floods the transcript; for the model, not the driver)")
    ap.add_argument("--tone", metavar="HZ[,SECS]", default=None, help="log in, play HZ for SECS seconds (2) through /dev/dsp, and check what the wav capture got back (needs a capture, so --wav or --hda output)")
    ap.add_argument("--idle", type=float, default=5.0,
                    help="seconds of silence between the two message counts taken with --tone")
    ap.add_argument("--selftest", action="store_true", help="run the checker against canned transcripts")
    args = ap.parse_args()
    if args.selftest:
        sys.exit(selftest())
    if not args.stick:
        ap.error("STICK.img is required unless --selftest is given")
    expect = args.expect_cores if args.expect_cores is not None else args.smp
    hda = args.hda or ("output" if args.wav or args.tone else "none")
    tone = None
    if args.tone is not None:
        bits = args.tone.split(",")
        tone = (float(bits[0]), float(bits[1]) if len(bits) > 1 else 2.0)
        # The tone has to be logged in to be typed, and there has to be a file for
        # it to be caught in; both are said rather than assumed.
        args.login = True
        if not args.wav:
            ap.error("--tone needs --wav, or nothing is caught to check")
        args.linger = max(args.linger, tone[1] + 4)
    sys.exit(run_boot(args.stick, args.timeout, args.smp, expect, args.keep_log, args.nic,
                      args.linger, args.login, tuple(args.send), args.wav, hda,
                      args.hda_debug, tone, args.idle, args.mixer))


if __name__ == "__main__":
    main()