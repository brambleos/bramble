#!/usr/bin/env python3
"""Append cases to corpus.tsv, recorded from the Mac's own grep and sed.

The corpus is ground truth: nothing here decides what an answer is, the Mac's
program does. Existing lines are left as they are; `--reset N` puts the file
back to its first N lines first, so recording again does not double the block.

Row kinds, in the first tab field:
  grep  argv joined by '~', input on stdin
  sed   same, script from argv (a '-' operand would be stdin; it is dropped,
        because BSD sed reads stdin when there is no file anyway)
  sedf  several inputs. The argv operands hold '@' where a file goes and '-'
        for stdin; the data field is stdin, then one part per '@', joined with
        \\x1f. The harness splits it the same way. Recorded by making real
        temporary files and running the real sed over them.
"""
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
GREP = "/usr/bin/grep"
SED = "/usr/bin/sed"

CASES = []


def g(args, data):
    CASES.append(("grep", list(args), data))


def s(args, data):
    CASES.append(("sed", list(args), data))


def sf(script_args, stdin, files):
    """`script_args` may place '@' (a file) and '-' (stdin) wherever the files
    are to be read; without an '@' they are appended in order."""
    argv = list(script_args)
    if "@" not in argv:
        argv += ["@"] * len(files)
    CASES.append(("sedf", argv, "".join([stdin] + ["\x1f" + f for f in files])))



# --- an empty match in `s`: the rule that came out of these ------------------
for data in ("ba\n", "bb\n", "a\n", "aa\n", "baa\n", "\n", "b\n", "abc\n",
             "xax\n", "a b\n", "ab\n", "b\n", "ababab\n", "xaby\n"):
    s(["-e", "s/a*/X/g", "-"], data)
    s(["-e", "s/\\(ab\\)*/X/g", "-"], data)
    s(["-e", "s/x*/X/g", "-"], data)
    s(["-e", "s/^/X/g", "-"], data)
    s(["-e", "s/$/X/g", "-"], data)
    s(["-e", "s/b*$/X/g", "-"], data)
    s(["-e", "s/ */X/g", "-"], data)
    s(["-e", "s/a*/X/1", "-"], data)
    s(["-e", "s/a*/X/2", "-"], data)
    s(["-e", "s/a*/X/3", "-"], data)
    s(["-e", "s/x*/X/3", "-"], data)
    s(["-e", "s/x*/X/4", "-"], data)
    s(["-e", "s/a*/X/gp", "-"], data)
    s(["-n", "-e", "s/a*/X/gp", "-"], data)
s(["-E", "-e", "s/(ab)*/X/g", "-"], "ababab\n")
s(["-E", "-e", "s/a*/X/g", "-"], "ba\n")
s(["-e", "s/a/&&/g", "-"], "aa\n")
s(["-n", "-e", "s/a/a/gp", "-"], "a\n")
s(["-n", "-e", "s/^/X/gp", "-"], "q\n")
# --- what a broken expression is called --------------------------------------
for bad in ("s/[ab/X/", "s/[a\\(b/X/", "s/\\(a/X/", "s/a\\{2,1\\}/X/", "s/a\\{0\\}*/X/g",
            "s/\\/X/", "s/a*/X/0", "s/a*/X/2g", "s/a/b/1p", "s/ab", "s/ab/", "s/a/b",
            "y/ab", "y/ab/", "y/ab/c", "y/ab/c/", "y/ab/cd/", "/[ab/d", "/a/,/[b/d"):
    s(["-e", bad, "-"], "ab\n")
g(["-e", "[ab", "-"], "ab\n")
g(["-E", "-e", "[ab", "-"], "ab\n")
g(["-e", "\\(a", "-"], "ab\n")
g(["-e", "[[:foo:]]", "-"], "ab\n")
# --- a delimiter inside brackets, and an empty line --------------------------
s(["-e", "s/[/]b/X/", "-"], "/b\na[b\n")
s(["-e", "s/[a^]b/X/", "-"], "^b\nab\n")
s(["-e", "s/ab/X/", "-"], "\nfoo\n")
g(["-e", "foo", "-"], "\nfoo\n")
g(["-e", "abcde", "-"], "ab\n\nabcde\n")
g(["-e", "hello", "-"], "\n")

F1 = "one\ntwo\nthree\n"
F2 = "four\nfive\n"
F3 = "six\n"

# --- several files are one stream -------------------------------------------
sf(["-n", "$p"], "", [F1, F2])
sf(["-n", "$p"], "", [F1, F2, F3])
sf(["-n", "$p"], "", [F1])
sf(["-n", "="], "", [F1, F2])
sf(["-n", "1p"], "", [F1, F2])
sf(["-n", "4p"], "", [F1, F2])
sf(["-n", "2,4p"], "", [F1, F2])
sf(["-n", "/two/,/five/p"], "", [F1, F2])
sf(["-n", "p"], "", [F1, F2])
sf(["-n", "$="], "", [F1, F2])
sf(["-n", "1p", "2p"], "", [F1, F2])
sf(["-e", "s/o/X/g", "-n", "$p"], "", [F1, F2])
# `-` among the files keeps its place: BSD sed on this Mac reads a file called
# `-` rather than stdin, so it cannot be recorded from it. It is checked at the
# console instead (see out/n-regex2.md).
# --- with -e, every other argument is a file -------------------------------
s(["-e", "s/a/b/", "FILE"], "a\n")
s(["-e", "s/a/b/", "-"], "a\n")
# --- addresses -------------------------------------------------------------
s(["-n", "1p", "-"], F1)
s(["-n", "2p", "-"], F1)
s(["-n", "$p", "-"], F1)
s(["-n", "1,$p", "-"], F1)
s(["-n", "2,$p", "-"], F1)
s(["-n", "1!p", "-"], F1)
s(["-n", "/two/p", "-"], F1)
s(["-n", "/O/I p", "-"], F1)
s(["-n", "2,+1p", "-"], F1)
s(["-n", "1,1p", "-"], F1)
s(["-n", "3,1p", "-"], F1)
s(["-n", "/two/,/three/p", "-"], F1)
s(["-n", "/two/,/one/p", "-"], F1)
s(["-n", "0,2p", "-"], F1)
s(["-n", "\\xaxp", "-"], F1)
s(["-n", "/one/s//X/p", "-"], F1)
s(["-n", "/one/,/four/p", "-"], F1)
s(["-n", "1,x"], F1)
s(["-n", "1,"], F1)
s(["-n", "//p"], F1)
s(["-n", "/two/!p", "-"], F1)
s(["-n", " 2 , 3 p", "-"], F1)
s(["-n", "1p2", "-"], F1)
s(["-n", "1e", "-"], F1)
s(["1q", "-"], F1)
s(["-n", "2q", "-"], F1)
s(["-E", "-n", "$/p", "-"], F1)


def esc(b: bytes) -> str:
    t = b.decode("utf-8", "surrogateescape")
    return (
        t.replace("\\", "\\\\")
        .replace("~", "\\~")
        .replace("\t", "\\t")
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\x1f", "\\x1f")
    )


def unparse(tool, argv, data):
    """One corpus line."""
    return "\t".join(
        [
            tool,
            "~".join(esc(x.encode()) for x in argv),
            esc(data if isinstance(data, bytes) else data.encode()),
        ]
    )



# --- a semicolon between commands, which the man page allows -----------------
for data in ("a\nb\nc\n", "x;y\nq\n"):
    s(["-e", "1p;$p", "-"], data)
    s(["-e", "s/a/X/;s/b/Y/", "-"], data)
    s(["-e", "1s/a/X/;2p", "-"], data)
    s(["-e", "p;;$p", "-"], data)
    s(["-e", "s/a/X/ ; s/b/Y/", "-"], data)
    s(["-e", "s/;/X/", "-"], data)
    s(["-e", "/;/p", "-"], data)
    s(["-e", "a hi;b", "-"], data)
    s(["-e", "1p;$p;s/x/Q/", "-"], data)
sf(["-e", "1p;$p"], "", ["a\nb\n", "c\nd\n"])
sf(["-n", "1p;$p", "@"], "", ["one\ntwo\nthree\n"])


# --- ^ and $ away from the ends, which differ between the modes --------------
# re_format: in an ERE the assertion is an atom wherever it appears; in a BRE
# it stays an ordinary character unless it leads the RE or a `\(` group.
for pat in ("^^b", "^a", "a^b", "2*^", "$$", "^^", "x^y", "a^", "(^a)", "$a",
            "a|$b", r"\(a^)", r"\(a$)", r"\(\(^a\)\)"):
    for line in ("a^b", "ab", "b", "a$^b", "a$b", "aa", "ba", "a2^"):
        for data in (line + "\n", "x\n" + line + "\n"):
            g(["-c", pat, "-"], data)
            g(["-E", "-c", pat, "-"], data)
            s(["-e", "s/" + pat + "/Q/", "-"], data)
            s(["-E", "-e", "s/" + pat + "/Q/", "-"], data)


# --- braces that are not intervals, and \| in each mode ---------------------
for pat in ("b{?", "a{*", "1*{*", ".{?()", "a{,}b", "a{", "a{x", "a{0}",
            "a{2,", "2\\|b?", "a\\|b", "\\(a\\|b\\)", "^\\|b", "b{2,3}"):
    for line in ("bab", "aaa", "ba", "ab", "2", "2|b", "a|b", "b{?", "a{"):
        data = line + "\n"
        g(["-c", pat, "-"], data)
        g(["-E", "-c", pat, "-"], data)
        s(["-e", "s/" + pat + "/[&]/g", "-"], data)
        s(["-E", "-e", "s/" + pat + "/[&]/g", "-"], data)

def main():
    keep = None
    if "--reset" in sys.argv:
        keep = int(sys.argv[sys.argv.index("--reset") + 1])
    path = os.path.abspath(os.path.join(HERE, "..", "tools", "regex-host", "corpus.tsv"))
    lines = [l for l in open(path).read().split("\n") if l]
    if keep is not None:
        lines = lines[:keep]
    before = len(lines)
    out = []
    for case in CASES:
        tool, argv, data = case
        if tool == "sedf":
            parts = data.split("\x1f")
            stdin, files = parts[0], parts[1:]
            d = tempfile.mkdtemp(prefix="reccases-")
            names = []
            for n, body in enumerate(files):
                f = os.path.join(d, "f%d" % (n + 1))
                with open(f, "wb") as h:
                    h.write(body.encode())
                names.append(f)
            # Put the names back where the '@' markers were.
            real, it = [], iter(names)
            for a in argv:
                real.append(next(it) if a == "@" else a)
            r = subprocess.run([SED] + real, input=stdin.encode(), capture_output=True)
            shutil.rmtree(d, ignore_errors=True)
            out.append(
                unparse("sed", argv, data)
                + "\t"
                + "\t".join([str(r.returncode), esc(r.stdout), esc(r.stderr)])
            )
            continue
        if tool == "sed" and argv and argv[-1] == "-":
            argv = argv[:-1]  # stdin is what sed reads when there is no file
        args = [GREP if tool == "grep" else SED] + list(argv)
        r = subprocess.run(args, input=data.encode(), capture_output=True)
        out.append(
            unparse(tool, argv, data)
            + "\t"
            + "\t".join([str(r.returncode), esc(r.stdout), esc(r.stderr)])
        )
    with open(path, "w") as f:
        f.write("\n".join(lines + out) + "\n")
    print(f"was {before} lines, added {len(out)}, now {before + len(out)}")


if __name__ == "__main__":
    main()
