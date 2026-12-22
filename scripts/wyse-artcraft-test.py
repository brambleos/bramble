#!/usr/bin/env python3
"""GridCraft on the emulated Dell, from the package to a checked file.

usage: python3 -I scripts/wyse-artcraft-test.py REPO KEY OUT [driver options, --kernel for one]

REPO is a folder made by scripts/pkgrepo.py that holds gridcraft and gridcraft-app, KEY its public
key in hex. It installs them, starts the program from Spotlight, types a table and quits with
it unsaved. On the way it checks what the desktop does for such programs:

  - F2 reaches the program (it opens the cell for editing), and letters typed at once all arrive
  - a program that asks whether to save is left alone, however long the answer takes
  - its Save dialog stays in front when its other window is clicked
  - a window that shows nothing new costs no frame

and in the end that the .xlsx holds the table, the formulas and their results.
"""
import base64, io, os, re, subprocess, sys, zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
STEPS = """ask pkg repo $URL %s
ask pkg update
ask pkg install gridcraft; pkg verify gridcraft gridcraft-app
expect gridcraft-app [0-9.]+: ok[^!]* 0 damaged
ask echo > ~/.bramble-egui-stats
mark start
key meta_l-spc 1.5
type GridCraft
pump 1
key ret 0.1
wait 60 opened window[^\\n]*
pump 6
type Month
key tab 0.1
type Sales
key ret 0.1
type January
key tab 0.1
type 1250
key ret 0.1
type February
key tab 0.1
type 1475.5
key ret 0.1
type Tot
key ret 0.5
key up 0.3
key f2 0.5
type al
key tab 0.3
type =SUM(B2:B3)
key ret 2
ask echo > ~/.bramble-egui-stats
pump 15
ask echo frames $(grep -c frame ~/.bramble-egui-stats)
expect frames 0
key meta_l-q 8
shot prompt
click 934 578 3
shot front
click 300 1000 1.5
shot still
same front still 720,640,1380,870
click 1306 845 4
shot saved
ask base64 /root/Documents/Book1.xlsx
expect UEsD
"""


def main():
    repo, key, out = sys.argv[1:4]
    os.makedirs(out, exist_ok=True)
    script = os.path.join(out, "steps.txt")
    with open(script, "w") as f:
        f.write(STEPS % key)
    p = subprocess.run([sys.executable, "-I", os.path.join(HERE, "wyse-drive.py"), "--out", out, "--serve", repo, "--script", script] + sys.argv[4:], stdout=subprocess.PIPE, text=True)
    sys.stdout.write(re.sub(r"(?m)^[A-Za-z0-9+/=]{60,}\n", "", p.stdout))
    if p.returncode:
        return p.returncode
    text = p.stdout.split("ask base64", 1)[1]
    data = base64.b64decode("".join(re.findall(r"(?m)^[A-Za-z0-9+/=]{4,}$", text)))
    z = zipfile.ZipFile(io.BytesIO(data))
    sheet = z.read("xl/worksheets/sheet1.xml").decode()
    words = re.findall(r"<t[^>]*>([^<]*)</t>", z.read("xl/sharedStrings.xml").decode())
    bad = 0
    for name, ok in (("the words", words == ["Month", "Sales", "January", "February", "Total"]), ("the numbers", "<v>1250</v>" in sheet and "<v>1475.5</v>" in sheet),
                     ("the formula and its result", re.search(r"<f>SUM\(B2:B3\)</f><v>2725.5</v>", sheet))):
        print("%s %s" % ("ok  " if ok else "FAIL", name))
        bad |= not ok
    if bad:
        print(words, sheet[:1500])
    print("wyse-artcraft-test: " + ("FAILED" if bad else "all ok"))
    return int(bad)


if __name__ == "__main__":
    sys.exit(main())
