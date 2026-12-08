#!/usr/bin/env python3
import os
import shutil
import subprocess
import sys


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def run(command, cwd=None):
    done = subprocess.run(command, cwd=cwd, capture_output=True, text=True)
    if done.returncode != 0:
        fail(f"{' '.join(command)} failed in {cwd or os.getcwd()}:\n{done.stdout}{done.stderr}")
    return done


def main():
    tool, apps_dir = os.path.abspath(sys.argv[1]), sys.argv[2]
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if not os.path.isfile(tool):
        fail(f"bramble-app is missing at {tool}")
    work = os.path.join(root, "build", "sdk-check")
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    for kind, name in (("rust", "hello-rust"), ("c", "hello-c")):
        run([tool, "new", kind, name], work)
        project = os.path.join(work, name)
        run([tool, "build", "--release"], project)
        made = os.path.join(project, f"{name}.app")
        if not os.path.isfile(made):
            fail(f"bramble-app build did not produce {made}")
        shutil.copy(made, os.path.join(apps_dir, f"{name}.app"))
        wrong = run([tool, "build", "--release"], project)
        if "built" not in wrong.stdout:
            fail("a second build in the same project failed")
    for name in ("portdemo", "cmakedemo", "rustdemo"):
        project = os.path.join(work, name)
        shutil.copytree(os.path.join(root, "sdk", "port-examples", name), project)
        done = run([tool, "port"], project)
        if "built with" not in done.stdout:
            fail(f"bramble-app port did not say how it built {name}")
        shutil.copy(os.path.join(project, f"{name}.app"), os.path.join(apps_dir, f"{name}.app"))
    for name in ("bterm", "bedit", "bview"):
        project = os.path.join(root, "sdk", "apps", name)
        run([tool, "build", "--release"], project)
        shutil.copy(os.path.join(project, f"{name}.app"), os.path.join(apps_dir, f"{name}.app"))
    print("sdk: built hello-rust.app and hello-c.app from the templates, ported portdemo (make), cmakedemo (cmake) and rustdemo (cargo), and built bterm, bedit and bview")


if __name__ == "__main__":
    main()
