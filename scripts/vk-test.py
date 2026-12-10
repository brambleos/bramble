#!/usr/bin/env python3
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("nettest", os.path.join(HERE, "net-test.py"))
net = importlib.util.module_from_spec(spec)
spec.loader.exec_module(net)


def main():
    tool, gcc, mesa, glslang = (os.path.abspath(a) for a in sys.argv[1:5])
    cpio, qemu = sys.argv[5], sys.argv[6:]
    work = tempfile.mkdtemp(prefix="bramble-vk-")
    env = dict(os.environ)
    for line in subprocess.run([tool, "env"], capture_output=True, text=True, check=True).stdout.splitlines():
        m = re.match(r"export (\w+)='(.*)'$", line)
        if m:
            env[m.group(1)] = m.group(2)
    usr = os.path.join(work, "usr")
    spv = os.path.join(work, "spv")
    os.makedirs(os.path.join(usr, "bin"))
    os.makedirs(spv)
    for name in ("tri.vert", "tri.frag", "fill.comp"):
        subprocess.run([glslang, "-V", "--vn", name.replace(".", "_"), "-o", os.path.join(spv, name + ".h"), os.path.join(HERE, "vk", name)],
                       check=True, capture_output=True)
    runtime = [os.path.join(gcc, "lib64", "libstdc++.a"), os.path.join(gcc, "lib", "gcc", "aarch64-linux-musl", "16.2.0", "libgcc.a"), "-lm", "-pthread"]
    subprocess.run([env["CC"], "-O2", "-Wall", "-s", "-o", os.path.join(usr, "bin", "vk-test"), os.path.join(HERE, "vk", "vktest.c"), f"-I{spv}",
                    f"-I{os.path.join(HERE, '..', 'sdk', 'include')}", f"-I{mesa}/include", f"-L{mesa}/lib", "-lvulkan", *runtime], env=env, check=True)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{usr}"], check=True)
    g = net.Guest(qemu)
    g.deadline = time.time() + 300
    try:
        g.login()
        text = g.run("vk-test; echo vk\"\"-done-$?", "vk-done-", "vk-test did not finish", 80)
        g.finish()
    finally:
        g.close()
    if "vk test: all ok" not in text or "vk-done-0" not in text:
        print("\nFAIL:\n" + "\n".join(l for l in text.splitlines() if l.startswith("BAD")))
        return 1
    device = re.search(r"device (.+?), Vulkan", text)
    print(f"\nPASS: {device.group(1) if device else 'lavapipe'}: instance and device, a SPIR-V triangle with pushed and interpolated colours, "
          "a compute dispatch, headless swapchain frames and the Bramble window surface")
    return 0


if __name__ == "__main__":
    sys.exit(main())
