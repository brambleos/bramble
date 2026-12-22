"""The licence texts of every crate in a program: notices.py PACKAGE TARGET [cargo options]

Run in the program's source folder. Each text is printed once, under the crates it covers; a crate
without a file of its own is named with the licence it states.
"""
import json
import pathlib
import subprocess
import sys

package, target, *options = sys.argv[1:]
meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target, *options],
    check=True, stdout=subprocess.PIPE).stdout)
crates = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
todo = [p["id"] for p in meta["packages"] if p["name"] == package and p["source"] is None]
seen = set(todo)
while todo:
    for dep in nodes[todo.pop()]["deps"]:
        if dep["pkg"] not in seen and any(k["kind"] is None for k in dep["dep_kinds"]):
            seen.add(dep["pkg"])
            todo.append(dep["pkg"])
texts, bare = {}, []
for crate in sorted((crates[i] for i in seen), key=lambda p: (p["name"], p["version"])):
    name = f"{crate['name']} {crate['version']} ({crate['license'] or 'see its files'})"
    folder = pathlib.Path(crate["manifest_path"]).parent
    files = [f for f in sorted(folder.iterdir()) if f.is_file()
             and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE"))]
    for f in files:
        texts.setdefault(f.read_text(errors="replace").strip(), []).append(name)
    if not files:
        bare.append(name)
print(f"{len(seen)} crates are part of {package}.\n")
print("Without a licence file of their own:\n" + "".join(f"  {b}\n" for b in bare))
for text, names in texts.items():
    print("=" * 78 + "\n" + "".join(f"  {n}\n" for n in names) + "\n" + text + "\n")
