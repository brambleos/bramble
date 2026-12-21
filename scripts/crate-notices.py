#!/usr/bin/env python3
# crate-notices.py — the licence notices of the third-party Rust crates we ship.
#
# Three of the programs we put on the card link crates that belong to other
# people: glance (sdk/apps/glance, through sdk/crates/glance-data), preview
# (sdk/apps/preview) and launchd (system/launchd).  MIT, BSD, ISC and the rest
# ask that the copyright line and the licence text travel with the program, so
# this script collects, for each of the two shipped targets, the normal
# (linked) dependencies of those programs and writes
# docs/third-party-crates.txt: one block per distinct licence text, the crates
# it covers (name,
# version, copyright line) above it, the text itself below.  The same text
# appears only once.
#
# The set we are willing to ship: MIT, Apache-2.0, BSD-2/3-Clause, ISC, Zlib,
# Unicode-3.0, CC0/0BSD/Unlicense, IJG and CDLA-Permissive-2.0.  A crate with
# an AND licence expression needs every part of it (MIT, Apache-2.0, then the
# one that is there, per part).  A crate with no licence file, or whose chosen
# licence is not in that set, is listed at the top under "LOOK AT THIS" and
# the script ends with 1, so a human has to decide what to do with it.  A
# crate under LOOK AT THIS still has its text in the file when there is one.
#
#   make notices        regenerate docs/third-party-crates.txt (exits 1 if any
#                       crate is listed under LOOK AT THIS)
#   make check-notices  fail if the committed file would change
#
# Standard library only; it shells out to `cargo metadata --offline` and reads
# the licence files out of ~/.cargo/registry/src.  No network.

import json
import os
import re
import subprocess
import sys

# The shipped programs and their manifests, relative to the repository root.
PROGRAMS = [
    ("glance", "sdk/apps/glance"),
    ("preview", "sdk/apps/preview"),
    ("launchd", "system/launchd"),
    # The four WireGuard programs are one crate: user/linux/wireguardd builds
    # wireguardd, wg, wg-quick and wireguardctl from it, and every one of them
    # links the same boringtun.
    ("wireguard", "user/linux/wireguardd"),
]
# The two targets the card actually runs.
TARGETS = ["aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl"]
OUTPUT = os.path.join("docs", "third-party-crates.txt")

# The file names a crate may carry its licence under.
FILE_PATTERNS = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE")

# The permissive licences we are willing to ship; anything else is LOOK AT THIS.
ALLOWED = {
    "MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC",
    "Zlib", "Unicode-3.0", "CC0-1.0", "0BSD", "Unlicense", "IJG",
    "CDLA-Permissive-2.0",
}

# Crates with no licence file in their own folder: take the text from another
# crate's folder instead.  key (name, version) -> (source name, source
# version, the line to print under the crate's name).
BORROWED = {
    ("alloc-stdlib", "0.2.4"):
        ("alloc-no-stdlib", "2.0.4",
         "(no licence file in the crate; text of alloc-no-stdlib 2.0.4, same authors)"),
}

# Crates that declare a licence in Cargo.toml and carry no text of it in the
# published crate.  The standard text of the named licence is shipped in its
# place, with the copyright line written from what the crate's own manifest
# says about who holds it, and the note below printed in the crate's place in
# the document.  boringtun's crate is like this: `license = "BSD-3-Clause"`,
# three authors at cloudflare.com, and the tarball holds Cargo.toml, README.md,
# benches and src, and no licence file.
STANDARD = {
    ("boringtun", "0.7.1"): (
        "BSD-3-Clause",
        "Copyright (c) 2017, Cloudflare, Inc. and the boringtun authors",
        "(the crate declares BSD-3-Clause and carries no licence text; below is "
        "the standard text of that licence, with the holders as its manifest "
        "names them)"),
}

BSD3 = """Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright notice,
   this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""


def repo_root():
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


# --------------------------------------------------------------------------- #
# cargo metadata
# --------------------------------------------------------------------------- #
def cargo_metadata(prog_dir, target):
    cmd = ["cargo", "metadata", "--offline", "--format-version", "1",
           "--filter-platform", target]
    try:
        p = subprocess.run(cmd, cwd=os.path.join(repo_root(), prog_dir),
                           capture_output=True, text=True, timeout=300)
    except subprocess.TimeoutExpired:
        sys.exit(f"crate-notices: cargo metadata timed out for {prog_dir} {target}")
    if p.returncode != 0:
        sys.exit(f"crate-notices: cargo metadata failed for {prog_dir} {target}:\n"
                 f"{p.stderr.strip()[-2000:]}")
    return json.loads(p.stdout)


def is_proc_macro(pkg):
    """A package that is only a proc-macro: compiled at build time to generate
    code, but not linked into the program, so it does not need a notice."""
    kinds = [t.get("kind") for t in pkg.get("targets", [])]
    return any(k == ["proc-macro"] for k in kinds) and not any(k == "lib" for k in kinds)


def normal_closure(data):
    """Ids of every package reachable from the root through normal deps only.

    An edge is followed when any of its dep_kinds has kind None (a normal
    dependency).  Build scripts and dev-deps are not linked into the program,
    so their edges (kind build/dev) are not followed.  A proc-macro package is
    not followed either: it runs at build time, not in the program, and its
    own dependencies (syn, quote, proc-macro2, unicode-ident, ...) then go with
    it unless some linked crate depends on them directly.
    """
    byid = {n["id"]: n for n in data["resolve"]["nodes"]}
    pkgmap = {p["id"]: p for p in data["packages"]}
    seen = {data["resolve"]["root"]}
    stack = [data["resolve"]["root"]]
    while stack:
        node = byid.get(stack.pop())
        if node is None:
            continue
        for dep in node["deps"]:
            if dep["pkg"] in seen:
                continue
            if any(k.get("kind") is None for k in dep.get("dep_kinds", [])):
                p = pkgmap.get(dep["pkg"])
                if p and is_proc_macro(p):
                    continue
                seen.add(dep["pkg"])
                stack.append(dep["pkg"])
    return seen


# --------------------------------------------------------------------------- #
# the registry
# --------------------------------------------------------------------------- #
def registry_lookup():
    """Map '<name>-<version>' to its unpacked folder in ~/.cargo/registry/src."""
    base = os.path.join(os.path.expanduser("~"), ".cargo", "registry", "src")
    lookup = {}
    for d in sorted(os.listdir(base)):
        index = os.path.join(base, d)
        if not os.path.isdir(index):
            continue
        for sub in os.listdir(index):
            folder = os.path.join(index, sub)
            if os.path.isdir(folder):
                lookup.setdefault(sub, folder)
    return lookup


def license_files(folder):
    out = []
    for f in os.listdir(folder):
        if f.upper().startswith(FILE_PATTERNS) and os.path.isfile(os.path.join(folder, f)):
            out.append(f)
    return sorted(out)


# --------------------------------------------------------------------------- #
# classifying a licence file by its text
# --------------------------------------------------------------------------- #
def classify(text):
    # Collapse whitespace (including the line breaks a long grant is wrapped
    # across) so the signature checks work on the wrapped and un-wrapped text.
    t = re.sub(r"\s+", " ", text.lower().replace("\u00a0", " "))
    if "apache license" in t and "version 2.0" in t:
        return "Apache-2.0"
    if "permission is hereby granted, free of charge" in t and (
            "the software is provided" in t or "the software is distributed" in t):
        return "MIT"
    if "permission to use, copy, modify, and distribute this software for any purpose" in t:
        return "0BSD"
    if "permission to use, copy, modify, and/or distribute this software" in t:
        return "ISC"
    if "this is free and unencumbered software released into the public domain" in t:
        return "Unlicense"
    if "cc0 1.0 universal" in t or ("creative commons" in t and "no copyright" in t):
        return "CC0-1.0"
    if "community data license agreement" in t:
        return "CDLA-Permissive-2.0"
    if "this software is provided" in t and "as-is" in t:
        return "Zlib"
    if "redistribution and use in source and binary forms, with or without " \
       "modification, are permitted provided that the following conditions" in t:
        return "BSD-3-Clause" if ("endorse or promote" in t or
                                  "specific prior written permission" in t) else "BSD-2-Clause"
    if "unicode, inc." in t and "unicode" in t and "license" in t:
        return "Unicode-3.0"
    if "independent jpeg group" in t or re.search(r"\bijg\b", t):
        return "IJG"
    return None


# The first line anywhere in the file that carries a copyright notice with a
# real year.  The Apache appendix's placeholder "Copyright [yyyy] [name of
# copyright owner]" has no digits, so it does not count.
COPYRIGHT_YEAR = re.compile(r"copyright[^\n]*?\b(19\d{2}|20\d{2})\b", re.I)
COMMENT_LEAD = re.compile(r"^[#>*/*\s]+")


def copyright_line(text):
    for line in text.splitlines():
        if COPYRIGHT_YEAR.search(line):
            s = COMMENT_LEAD.sub("", line.strip()).strip()
            if s:
                return s
    return None


# The first line that starts the actual grant of the licence; everything from
# it on is the text that gets printed (and grouped).
BODY_START = re.compile(
    r"permission is hereby granted|redistribution and use in source|"
    r"this software is provided|apache license|terms and conditions|"
    r"unicode,?\s?inc|unicode license|this is free and unencumbered|"
    r"cc0\s?1\.0|independent jpeg group|permission to use, copy|"
    r"the above copyright notice|license,?\s?version|version 2\.0|"
    r"^1\.\s+definitions",
    re.I)


def split_body(text):
    """The part of a licence file that is the grant: from its first body line
    on.  Used as the key that groups identical texts."""
    lines = text.splitlines()
    for i, l in enumerate(lines):
        if BODY_START.search(l):
            return "\n".join(lines[i:])
    return text


def normalise(text):
    return re.sub(r"\s+", " ", text).strip()


# --------------------------------------------------------------------------- #
# SPDX expressions
# --------------------------------------------------------------------------- #
def split_top_and(expr):
    """Split an SPDX expression on top-level ' AND ' (outside brackets)."""
    parts, cur, depth, i = [], "", 0, 0
    while i < len(expr):
        c = expr[i]
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
        elif depth == 0 and expr[i:i + 5] == " AND ":
            parts.append(cur.strip())
            cur = ""
            i += 5
            continue
        cur += c
        i += 1
    parts.append(cur.strip())
    return [p for p in parts if p]


def part_ids(part):
    """The set of SPDX identifiers named in one part of an expression."""
    s = part.replace("(", " ").replace(")", " ").replace("OR", " ")
    return set(t for t in re.split(r"[\s,]+", s) if t)


# --------------------------------------------------------------------------- #
# per crate
# --------------------------------------------------------------------------- #
def choose(files_classified):
    """MIT first, else Apache-2.0, else the one that is there."""
    for wanted in ("MIT", "Apache-2.0"):
        for fn, cat, txt in files_classified:
            if cat == wanted:
                return fn, cat, txt
    for fn, cat, txt in files_classified:
        if cat in ALLOWED:
            return fn, cat, txt
    return files_classified[0] if files_classified else None


def process(crate, lookup):
    """Return a record for one registry crate.  A record may contribute several
    text entries when its licence is an AND expression."""
    name, version = crate["name"], crate["version"]
    expr = crate.get("license") or ""

    # Which folder holds the text: the crate's own, or a borrowed one.
    note = None
    if (name, version) in BORROWED:
        bname, bver, note = BORROWED[(name, version)]
        folder = lookup.get(f"{bname}-{bver}")
    else:
        folder = lookup.get(f"{name}-{version}")

    files = []
    if folder:
        for fn in license_files(folder):
            with open(os.path.join(folder, fn), encoding="utf-8", errors="replace") as fh:
                txt = fh.read()
            files.append((fn, classify(txt), txt))

    # A crate that names a licence and ships no text of it: the standard text of
    # that licence stands in, and the note says so in the crate's own place in
    # the document.  Without this the crate lands in LOOK AT THIS and the
    # programme that links it is shipped without the notice it owes.
    standard = None
    if not files and (name, version) in STANDARD and expr in ALLOWED:
        cat, holder, why = STANDARD[(name, version)]
        standard = (f"{cat} (standard text, written from the licence itself)", cat,
                    f"{holder}\n\n{BSD3}" if cat == "BSD-3-Clause" else f"{holder}\n\n{expr}", why)
        files = [(standard[0], standard[1], standard[2])]
        note = standard[3]

    parts = split_top_and(expr)
    has_and = len(parts) >= 2
    selected, used, missing = [], set(), None

    if has_and:
        for part in parts:
            ids = part_ids(part)
            cands = [f for f in files if f[1] in ids and f[0] not in used]
            if not cands and len(ids) == 1:
                cands = [f for f in files if f[0] not in used and f[1] is not None]
            if cands:
                fn, cat, txt = choose(cands)
                used.add(fn)
                selected.append((fn, cat, txt))
            else:
                missing = part
        # a crate with an AND licence keeps its unrecognised files too, so
        # nothing in the folder is quietly dropped
        for fn, cat, txt in files:
            if cat is None and fn not in used:
                used.add(fn)
                selected.append((fn, cat, txt))
    else:
        pick = choose(files)
        if pick:
            selected.append(pick)

    # what, if anything, needs a human
    problem = None
    if not selected:
        problem = "no licence file in its crate folder"
    elif missing is not None:
        problem = f"no licence file for the '{missing}' part of '{expr}'"
    elif not has_and and standard is None:
        cat = selected[0][1]
        if cat not in ALLOWED:
            problem = f"{cat if cat is not None else 'unrecognised'} (outside the set we ship)"

    # the text entries this crate contributes (deduped by body)
    entries, seenk = [], set()
    for fn, cat, txt in selected:
        body = split_body(txt)
        key = normalise(body)
        if key in seenk:
            continue
        seenk.add(key)
        entries.append({"key": key, "label": cat if cat is not None else f"file {fn}",
                        "cp": copyright_line(txt), "body": body})

    return {"name": name, "version": version, "expr": expr, "problem": problem,
            "note": note, "has_file": bool(selected), "entries": entries}


# --------------------------------------------------------------------------- #
# the document
# --------------------------------------------------------------------------- #
def build_document(records):
    bad = sorted((r for r in records if r["problem"] is not None),
                 key=lambda r: (r["name"], r["version"]))

    # every text entry, from every crate (a look crate with text goes here too)
    groups = {}
    for r in records:
        for e in r["entries"]:
            g = groups.setdefault(e["key"], {"key": e["key"], "label": e["label"],
                                             "crates": [], "rep_body": e["body"]})
            g["crates"].append(r)
    for g in groups.values():
        # a crate may reach the same block twice through AND; keep it once
        g["crates"] = sorted({(c["name"], c["version"]): c for c in g["crates"]}.values(),
                             key=lambda c: (c["name"], c["version"]))

    order = sorted(groups.values(),
                   key=lambda g: (g["label"] or "", g["crates"][0]["name"],
                                  g["crates"][0]["version"]))

    L = []
    L.append("# Third-party Rust crate licences")
    L.append("#")
    L.append("# " + ", ".join(f"{n} ({d})" for n, d in PROGRAMS) + " are the")
    L.append("# programs we ship that link crates belonging to other people.")
    L.append("# Each block below is one distinct licence text; above it are the")
    L.append("# crates it covers, with their copyright lines, and the text itself")
    L.append("# below it.  The same text appears only once.  A crate with an AND")
    L.append("# licence (for example brotli: BSD-3-Clause AND MIT) stands above")
    L.append("# every part of it.  Where a crate names a licence in its manifest")
    L.append("# and carries no text of it in the published crate, the standard text")
    L.append("# of that licence stands in, and the note under the crate says so.")
    L.append("# MIT, BSD and ISC ask that the copyright line and the licence text")
    L.append("# travel with the program, so this file is installed at")
    L.append("# /usr/share/licenses/crates.txt on the card, and a package carries")
    L.append("# the texts of its own crates under /usr/share/licenses/NAME/.")
    L.append("#")
    L.append("# Regenerate with `make notices`; `make check-notices` fails if it")
    L.append("# is out of date.  Do not edit it by hand.")
    L.append("")
    if bad:
        L.append("LOOK AT THIS - listed at the top because this script cannot")
        L.append("ship these as-is: a crate with no licence file, or whose chosen")
        L.append("licence is not in the permissive set we ship.  When one has a")
        L.append("text, that text is also in a block below, so the card has it.")
        for r in bad:
            L.append(f"  {r['name']} {r['version']}  --  {r['problem']}")
        L.append("")

    for g in order:
        L.append("=" * 72)
        label = g["label"] or "unrecognised"
        L.append(f"{label}  ({len(g['crates'])} crate{'s' if len(g['crates']) != 1 else ''})")
        L.append("-" * 72)
        for c in g["crates"]:
            L.append(f"{c['name']} {c['version']}")
            # the note (a borrowed text) overrides the copyright line
            entry = next(e for e in c["entries"] if e["key"] == g["key"])
            if c["note"]:
                L.append(f"    {c['note']}")
            elif entry["cp"]:
                L.append(f"    {entry['cp']}")
            else:
                L.append("    (no copyright line in the licence file)")
        L.append("")
        L.append(g["rep_body"].rstrip())
        L.append("")
    while L and L[-1] == "":
        L.pop()
    return "\n".join(L) + "\n"


# --------------------------------------------------------------------------- #
def collect():
    lookup = registry_lookup()
    records = {}          # (name, version) -> record
    per_program_target = {}
    for name, pdir in PROGRAMS:
        for target in TARGETS:
            data = cargo_metadata(pdir, target)
            pkgmap = {p["id"]: p for p in data["packages"]}
            reg = []
            for i in normal_closure(data):
                p = pkgmap.get(i)
                if p and p.get("source") and p["source"].startswith("registry+"):
                    reg.append(p)
            per_program_target[(name, target)] = len(reg)
            for p in reg:
                key = (p["name"], p["version"])
                if key not in records:
                    rec = process(p, lookup)
                    rec["programs"] = [name]
                    records[key] = rec
                else:
                    records[key]["programs"].append(name)
    for r in records.values():
        r["programs"] = sorted(set(r["programs"]))
    return records, per_program_target


# --------------------------------------------------------------------------- #
# one file per crate, for a package's /usr/share/licenses folder
def write_package_dir(records, program, out_dir):
    """Write the licence texts of the crates `program` links into, one file per
    crate, and an index that says which crate each came from.  The texts are the
    ones the document above carries, in the same words, per crate instead of
    grouped: a package that ships a program owes the notices of what is inside
    that program alone, and a reader who has only the package should not have to
    pick their way through another program's crates."""
    mine = [r for r in records if program in r["programs"]]
    if not mine:
        sys.exit(f"crate-notices: no crate links into {program!r}; is it in PROGRAMS?")
    os.makedirs(out_dir, exist_ok=True)
    index = []
    for r in sorted(mine, key=lambda r: (r["name"], r["version"])):
        for e in r["entries"]:
            suffix = "" if len(r["entries"]) == 1 else "-" + re.sub(r"[^0-9A-Za-z.+-]+", "-", e["label"])
            file = f"{r['name']}-{r['version']}{suffix}.txt"
            head = [
                f"{r['name']} {r['version']}",
                f"licence: {r['expr'] or 'unknown'}",
                f"linked into: {', '.join(r['programs'])}",
            ]
            if r["note"]:
                head.append(f"note: {r['note']}")
            if e["cp"]:
                head.append(f"copyright: {e['cp']}")
            if r["problem"]:
                head.append(f"needs a look: {r['problem']}")
            body = "\n".join(["# " + line if line else "#" for line in head])
            with open(os.path.join(out_dir, file), "w", encoding="utf-8") as fh:
                fh.write(body + "\n\n" + e["body"].rstrip() + "\n")
            index.append(f"{file}\t{r['name']} {r['version']}\t{e['label'] or 'unrecognised'}")
    with open(os.path.join(out_dir, "INDEX.txt"), "w", encoding="utf-8") as fh:
        fh.write("\n".join([
            "Licence texts of the crates that compile into the programs in this",
            "package.  One file per crate, with the crate, its licence and the",
            "programme it is linked into above the text.  The same texts, grouped",
            "by licence, are in /usr/share/licenses/crates.txt on the card.",
            "", f"program: {program}", "",
        ] + index) + "\n")
    print(f"crate-notices: {len(mine)} crates, {len(index)} texts in {out_dir}")
    return 0


def main(argv):
    check = "--check" in argv
    debug = "--debug" in argv

    records, ppt = collect()
    ordered = sorted(records.values(), key=lambda r: (r["name"], r["version"]))

    if "--pkg-out" in argv:
        i = argv.index("--pkg-out")
        if len(argv) < i + 3:
            sys.exit("crate-notices: --pkg-out wants a folder and --program NAME")
        if "--program" not in argv:
            sys.exit("crate-notices: --pkg-out wants --program NAME as well")
        return write_package_dir(ordered, argv[argv.index("--program") + 1], argv[i + 1])

    if debug:
        print(f"{'crate':44} {'problem':40} parts")
        for r in ordered:
            files = ",".join(f"{e['label']}" for e in r["entries"]) or "(none)"
            print(f"{r['name']}-{r['version']:28} {str(r['problem'] or 'ok'):40} {files}")
        return 0

    doc = build_document(ordered)

    if check:
        if os.path.exists(OUTPUT):
            with open(OUTPUT, encoding="utf-8") as fh:
                current = fh.read()
        else:
            current = None
        if current != doc:
            sys.stderr.write("crate-notices: %s is out of date (run `make notices`)\n" % OUTPUT)
            return 1
        bad = [r for r in ordered if r["problem"] is not None]
        print("crate-notices: %s is up to date (%d crates, %d need a look)"
              % (OUTPUT, len(ordered), len(bad)))
        return 0

    os.makedirs(os.path.dirname(OUTPUT), exist_ok=True)
    with open(OUTPUT, "w", encoding="utf-8") as fh:
        fh.write(doc)

    # human summary on stdout
    print(f"crate-notices: wrote {OUTPUT}")
    print("  crates per program and target (normal deps, registry crates only):")
    for name, _ in PROGRAMS:
        a = ppt.get((name, "aarch64-unknown-linux-musl"), 0)
        x = ppt.get((name, "x86_64-unknown-linux-musl"), 0)
        print(f"    {name:8} aarch64={a:3}   x86_64={x:3}")
    print(f"  distinct third-party crates: {len(ordered)}")
    bad = [r for r in ordered if r["problem"] is not None]
    if bad:
        print("  LOOK AT THIS:")
        for r in bad:
            print(f"    {r['name']} {r['version']}  --  {r['problem']}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
