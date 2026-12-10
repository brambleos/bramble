#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("nettest", os.path.join(HERE, "net-test.py"))
net = importlib.util.module_from_spec(spec)
spec.loader.exec_module(net)


def login(g):
    if not g.pump("bramble login: ", 120):
        g.fail("kernel did not reach the login prompt")
    time.sleep(0.3)
    g.write("root\r")
    if not g.pump("Password: ", 10):
        g.fail("no password prompt")
    g.write("root\r")
    if not g.pump("root@bramble:~# ", 20):
        g.fail("root could not log in over the serial line")


def v3d_sim(g):
    login(g)
    raw = g.run("v3d-test --no-pixels; echo raw\"\"-done-$?", "raw-done-", "v3d-test did not finish", 60)
    hw = g.run("gl-test VC4 --no-pixels; echo gl\"\"-done-$?", "gl-done-", "gl-test on the simulated V3D did not finish", 120)
    soft = g.run("BRAMBLE_GL_DRIVER=softpipe gl-test; echo soft\"\"-done-$?", "soft-done-", "gl-test with softpipe forced did not finish", 120)
    lp = g.run("LIBGL_ALWAYS_SOFTWARE=1 gl-test llvmpipe; echo lp\"\"-done-$?", "lp-done-", "gl-test with llvmpipe forced did not finish", 120)
    gears = g.run("gears --bench 320 240 10; echo gears\"\"-done-$?", "gears-done-", "gears on the simulated V3D did not finish", 120)
    state = g.run("cat /proc/bramble/gpu3d; echo state\"\"-done-$?", "state-done-", "/proc/bramble/gpu3d could not be read", 20)
    g.finish()
    log = g.out.decode(errors="replace")
    problems = []
    if "v3d: simulated VideoCore IV V3D 2.1" not in log:
        problems.append("the kernel did not report the simulated V3D")
    if "v3d test: all ok" not in raw or "raw-done-0" not in raw:
        problems.append("v3d-test: " + "; ".join(l for l in raw.splitlines() if l.startswith("BAD")))
    if "gl test: all ok" not in hw or "gl-done-0" not in hw:
        problems.append("gl-test on vc4: " + "; ".join(l for l in hw.splitlines() if l.startswith("BAD")))
    if "gl test: all ok" not in soft or "soft-done-0" not in soft or "softpipe" not in soft:
        problems.append("BRAMBLE_GL_DRIVER=softpipe did not give a passing softpipe run")
    if "gl test: all ok" not in lp or "lp-done-0" not in lp:
        problems.append("LIBGL_ALWAYS_SOFTWARE=1 did not give a passing llvmpipe run")
    if "VC4" not in gears or "gears-done-0" not in gears:
        problems.append("gears did not run on vc4")
    jobs = re.search(r"jobs submitted: (\d+)\r?\njobs finished: (\d+)\r?\nrejected: (\d+)", state)
    free = re.search(r"buffers: (\d+) KiB free of (\d+) KiB", state)
    if not jobs or int(jobs.group(1)) < 20 or jobs.group(1) != jobs.group(2) or jobs.group(3) != "4":
        problems.append("/proc/bramble/gpu3d does not show the jobs all submitted and finished: " + " ".join(state.split()))
    if not free or int(free.group(2)) - int(free.group(1)) > 2048:
        problems.append("GPU buffers were not given back after the programs ended: " + " ".join(state.split()))
    rejected = re.findall(r"v3d: rejected a (?:shader|command list): [^\r\n]*", log)
    if len(rejected) != 4:
        problems.append("the validator did not reject exactly the four bad jobs v3d-test sends it: " + "; ".join(rejected))
    for bad in ("v3d: job", "Expect corruption", "wait failed"):
        if bad in log:
            problems.append(f"'{bad}' in the log")
    if problems:
        print("\nFAIL: " + "; ".join(problems))
        return 1
    print("\nPASS: the GPU device refuses bad requests, foreign handles, private, executable and out-of-range mappings and shader mappings;"
          f" Mesa's vc4 driver ran gl-test and gears through /dev/dri/card0 on the simulated V3D: all {jobs.group(1)} jobs' "
          "buffers, shaders, binning lists and render setups passed the kernel's validator and finished, and the buffers were freed; "
          "BRAMBLE_GL_DRIVER=softpipe and LIBGL_ALWAYS_SOFTWARE=1 (llvmpipe) still pass the pixel checks")
    return 0


def main():
    native = sys.argv[1] == "--native"
    sim = sys.argv[1] == "--v3d-sim"
    args = sys.argv[2:] if native or sim else sys.argv[1:]
    tool, gcc, mesa, cpio, qemu = os.path.abspath(args[0]), os.path.abspath(args[1]), os.path.abspath(args[2]), args[3], args[4:]
    work = tempfile.mkdtemp(prefix="bramble-gl-")
    env = dict(os.environ)
    for line in subprocess.run([tool, "env"], capture_output=True, text=True, check=True).stdout.splitlines():
        m = re.match(r"export (\w+)='(.*)'$", line)
        if m:
            env[m.group(1)] = m.group(2)
    usr = os.path.join(work, "usr")
    os.makedirs(os.path.join(usr, "bin"))
    os.makedirs(os.path.join(usr, "share", "gl-test"))
    source = os.path.join(HERE, "gl", "gltest.c")
    runtime = [os.path.join(gcc, "lib64", "libstdc++.a"), os.path.join(gcc, "lib", "gcc", "aarch64-linux-musl", "16.2.0", "libgcc.a"), "-lm", "-pthread"]
    if native:
        if not os.access(os.path.join(gcc, "bin", "gcc"), os.X_OK):
            print("FAIL: run make devtools first")
            return 1
        shutil.copy(source, os.path.join(usr, "share", "gl-test", "gltest.c"))
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{usr}", f"usr=@{gcc}", f"usr=@{mesa}"], check=True)
        g = net.Guest(qemu)
        g.deadline = time.time() + 900
        try:
            g.login()
            started = time.time()
            built = g.run("gcc -O2 -o /root/gl-native /usr/share/gl-test/gltest.c -lEGL -lGLESv2 -lstdc++ -lm -pthread && /root/gl-native | tail -n 2; echo native\"\"-done-$?",
                          "native-done-", "the native gcc build did not finish", 600)
            took = time.time() - started
            g.write("poweroff\r")
            g.proc.wait(timeout=30)
        finally:
            g.close()
        if "gl test: all ok" not in built or "native-done-0" not in built:
            print("\nFAIL: gcc on Bramble could not build and run the GL test with -lEGL -lGLESv2")
            return 1
        print(f"\nPASS: gcc on Bramble built the GL test with -lEGL -lGLESv2 -lstdc++ -lm -pthread and it passed ({took:.0f} s)")
        return 0
    subprocess.run([env["CC"], "-O2", "-Wall", "-s", "-o", os.path.join(usr, "bin", "gl-test"), source, f"-I{mesa}/include", f"-L{mesa}/lib", "-lEGL", "-lGLESv2", *runtime],
                   env=env, check=True)
    subprocess.run([env["CC"], "-O2", "-Wall", "-s", "-o", os.path.join(usr, "bin", "gears"), os.path.join(HERE, "..", "sdk", "apps", "gears", "main.c"), f"-I{mesa}/include",
                    f"-L{mesa}/lib", "-lEGL", "-lGLESv2", *runtime], env=env, check=True)
    if sim:
        subprocess.run([env["CC"], "-O2", "-Wall", "-s", "-o", os.path.join(usr, "bin", "v3d-test"), os.path.join(HERE, "gl", "v3dtest.c")], env=env, check=True)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{usr}"], check=True)
    g = net.Guest(qemu)
    g.deadline = time.time() + 300
    if sim:
        try:
            return v3d_sim(g)
        finally:
            g.close()
    try:
        g.login()
        text = g.run("gl-test llvmpipe; echo gl\"\"-done-$?", "gl-done-", "gl-test did not finish", 60)
        soft = g.run("GALLIUM_DRIVER=softpipe gl-test softpipe; echo soft\"\"-done-$?", "soft-done-", "gl-test on softpipe did not finish", 60)
        gears = g.run("gears --bench 640 480 60; echo gears\"\"-done-$?", "gears-done-", "the gears benchmark did not finish", 60)
        one = g.run("LP_NUM_THREADS=1 gears --bench 640 480 60; echo one\"\"-done-$?", "one-done-", "the one-thread gears benchmark did not finish", 60)
        slow = g.run("GALLIUM_DRIVER=softpipe gears --bench 640 480 30; echo slow\"\"-done-$?", "slow-done-", "the softpipe gears benchmark did not finish", 60)
        g.finish()
    finally:
        g.close()
    if "gl test: all ok" not in text or "gl-done-0" not in text:
        print("\nFAIL:\n" + "\n".join(l for l in text.splitlines() if l.startswith("BAD")))
        return 1
    if "gl test: all ok" not in soft or "soft-done-0" not in soft:
        print("\nFAIL on softpipe:\n" + "\n".join(l for l in soft.splitlines() if l.startswith("BAD")))
        return 1
    rates = {}
    for name, out, done, renderer in (("llvmpipe", gears, "gears-done-0", "llvmpipe"), ("llvmpipe on one thread", one, "one-done-0", "llvmpipe"),
                                      ("softpipe", slow, "slow-done-0", "softpipe")):
        fps = re.search(r"gears: \d+ frames in [\d.]+ s, ([\d.]+) fps", out)
        if not fps or done not in out or renderer not in out:
            print(f"\nFAIL: the gears benchmark on {name} did not run")
            return 1
        rates[name] = fps.group(1)
    print("\nPASS: EGL pbuffer, surfaceless and no-config contexts; OpenGL ES 2 clear, depth, blending, scissor, interpolation, textures, uniforms and framebuffer objects match the expected pixels"
          + ("; ES 3" if "an OpenGL ES 3 draw" in text else "") + ("; desktop OpenGL" if "immediate-mode" in text else "")
          + " on llvmpipe and on softpipe; gears at 640x480 offscreen: " + ", ".join(f"{v} fps on {k}" for k, v in rates.items()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
