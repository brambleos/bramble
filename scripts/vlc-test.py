#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("libstest", os.path.join(HERE, "libs-test.py"))
lt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lt)

MEDIA = [
    ("tone.flac", ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=8000:duration=0.5", "-ac", "1", "-c:a", "flac"]),
    ("tone.opus", ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=0.5", "-ac", "1", "-c:a", "libopus", "-b:a", "24k"]),
    ("halves.mkv", ["-f", "lavfi", "-i", "color=c=red:s=32x64:d=0.2,format=yuv420p[l];color=c=blue:s=32x64:d=0.2,format=yuv420p[r];[l][r]hstack", "-r", "25", "-c:v", "libx264", "-preset", "veryfast", "-qp", "10", "-pix_fmt", "yuv420p"]),
    ("halves.mp4", ["-f", "lavfi", "-i", "color=c=red:s=32x64:d=0.2,format=yuv420p[l];color=c=blue:s=32x64:d=0.2,format=yuv420p[r];[l][r]hstack", "-r", "25", "-c:v", "libsvtav1", "-crf", "10", "-pix_fmt", "yuv420p"]),
]


def make_media(work):
    made = {}
    for name, args in MEDIA:
        out = os.path.join(work, name)
        done = subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args, out], capture_output=True, text=True)
        if done.returncode == 0:
            made[name] = open(out, "rb").read()
        else:
            print(f"skipping {name}: host ffmpeg could not make it ({done.stderr.strip()[:120]})")
    return made


def unpng(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    at, idat, head = 8, b"", None
    while at < len(data):
        size, kind = struct.unpack_from(">I4s", data, at)
        body = data[at + 8:at + 8 + size]
        if kind == b"IHDR":
            head = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
        at += 12 + size
    width, height, depth, colour, _, _, interlace = head
    if depth != 8 or colour not in (2, 6) or interlace:
        raise ValueError(f"PNG kind {depth}/{colour}/{interlace} is not handled")
    bpp = 3 if colour == 2 else 4
    raw, stride, rows, prev = zlib.decompress(idat), width * bpp, [], bytearray(width * bpp)
    for y in range(height):
        kind, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for x in range(stride):
            a = line[x - bpp] if x >= bpp else 0
            b = prev[x]
            c = prev[x - bpp] if x >= bpp else 0
            if kind == 1:
                line[x] = (line[x] + a) & 255
            elif kind == 2:
                line[x] = (line[x] + b) & 255
            elif kind == 3:
                line[x] = (line[x] + (a + b) // 2) & 255
            elif kind == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(line)
        prev = line
    return width, height, lambda x, y: tuple(rows[y][x * bpp:x * bpp + 3])


def publish(work, root, key, vlc_dir, version):
    sdk = os.path.join(HERE, "..", "sdk")
    summary = dict(l.rstrip("\n").split(" ", 1) for l in open(os.path.join(sdk, "packages.txt")) if " " in l)
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        f.write(f"vlc-bin {version} {os.path.join(vlc_dir, 'vlc-bin.pkg')} {summary['vlc-bin']}\n")
        f.write(f"vlc {version} {os.path.join(vlc_dir, 'vlc.app')} {summary['vlc']}\n")
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, root, key, "100", "--info", os.path.join(sdk, "package-info.txt")], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: pkgrepo build: {done.stdout}{done.stderr}")


def main():
    pack, vlc_dir, cpio, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), sys.argv[3], sys.argv[4:]
    if not shutil.which("ffmpeg"):
        raise SystemExit("the VLC test makes its media with ffmpeg on the host; install it first")
    work = tempfile.mkdtemp(prefix="bramble-vlc-")
    empty = os.path.join(work, "usr")
    os.makedirs(os.path.join(empty, "share"))
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{empty}"], check=True)
    version = open(os.path.join(vlc_dir, "vlc.version")).read().strip()
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = lt.repo.public_key(lt.repo.read_key(key)).hex()
    publish(work, root, key, vlc_dir, version)
    media = make_media(work)
    httpd = lt.net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    g = lt.net.Guest(qemu)
    g.deadline = time.time() + 3000
    r = lt.Run(g)
    results, gaps = [], []
    quiet = "-I dummy --no-osd --no-spu --no-stats --no-media-library --play-and-exit"
    try:
        g.login()
        r.ok(f"pkg repo {url} {public}", ["Repository set."])
        r.ok("pkg update", ["2 packages (serial 100)"])
        start = time.time()
        r.ok("pkg install vlc", [f"Installed vlc-bin {version}.", f"Installed vlc {version}."], seconds=900)
        results.append(f"pkg install vlc brought vlc-bin {version} ({os.path.getsize(os.path.join(vlc_dir, 'vlc-bin.pkg')) >> 20} MB) and the vlc app in {time.time() - start:.0f} s")
        r.ok("test -x /usr/bin/vlc && test -f /Packages/vlc.app && test -f /usr/share/licenses/vlc-bin/COPYING && test -f /usr/share/licenses/vlc-bin/ffmpeg/COPYING.LGPLv2.1 && echo files-ok", ["files-ok"])
        r.ok("vlc --version", [f"VLC version {version}", "Compiled by bramble on bramble-sdk"], seconds=300)
        mods = r.ok("vlc --no-color --list > /root/modules.txt; wc -l < /root/modules.txt; cat /root/modules.txt", seconds=300)
        listed = set(re.findall(r"^\s+(\w+)\s", re.sub(r"\x1b\[[0-9;]*m", "", mods), re.M))
        missing = [m for m in ["avcodec", "mkv", "mp4", "flac", "opus", "dav1d", "png", "afile", "scene", "vdummy", "oss", "wl_shm", "xdg_shell", "hotkeys"] if m not in listed]
        if missing:
            g.fail(f"vlc --list does not show {missing}")
        count = re.search(r"^\s*(\d+)\s*$", mods, re.M)
        results.append(f"vlc lists {count.group(1) if count else '?'} lines of modules from its built-in plugin table, among them the codecs the test needs, OSS, wl_shm, xdg_shell and hotkeys")
        for name, data in media.items():
            r.put(f"/root/{name}", data)
        for name in [n for n in media if n.startswith("tone.")]:
            wav = f"/root/{name}.wav"
            got, text = r.step(f"vlc {quiet} --no-video --aout afile --audiofile-file {wav} --audiofile-format s16 /root/{name} vlc://quit; ls -l {wav}", 600)
            size = re.search(r"\s(\d+)\s+\S+\s+\S+\s+\S+\s+" + re.escape(wav), text)
            if got == 0 and size and int(size.group(1)) > 4000:
                results.append(f"vlc decoded {name} to a {size.group(1)}-byte WAV")
            else:
                gaps.append(f"{name}: status {got}: " + " / ".join(l.strip() for l in text.strip().splitlines()[-4:]))
        if "tone.flac" in media:
            got, text = r.step(f"vlc {quiet} --no-video --aout oss -vv /root/tone.flac vlc://quit > /root/oss.log 2>&1; echo vlc-st-$?; grep -i -e 'using OSS device' -e 'audio output error' -e 'no suitable audio output' /root/oss.log | head -5", 600)
            lines = [l.strip() for l in text.splitlines() if "grep" not in l]
            said = "\n".join(lines)
            if got == 0 and "vlc-st-0" in said and "using OSS device: /dev/dsp" in said and not re.search(r"audio output error|no suitable audio output", said, re.I):
                results.append("vlc played tone.flac through its OSS output on /dev/dsp")
            else:
                gaps.append("OSS: " + " / ".join(lines[-4:]))
        for name in [n for n in media if n.startswith("halves.")]:
            shots = f"/root/shots-{name.split('.')[1]}"
            got, text = r.step(f"mkdir -p {shots} && vlc {quiet} --no-audio --vout vdummy --video-filter scene --scene-format png --scene-ratio 1 --scene-replace --scene-prefix shot --scene-path {shots} /root/{name} vlc://quit; ls {shots}", 600)
            if got != 0 or "shot.png" not in text:
                gaps.append(f"{name}: status {got}: " + " / ".join(l.strip() for l in text.strip().splitlines()[-4:]))
                continue
            dump = r.ok(f"base64 {shots}/shot.png")
            data = __import__("base64").b64decode("".join(l.strip() for l in dump.splitlines() if re.fullmatch(r"[A-Za-z0-9+/=]+", l.strip())))
            try:
                width, height, at = unpng(data)
            except (ValueError, zlib.error, struct.error) as e:
                gaps.append(f"{name}: the saved frame is not a readable PNG ({e}, {len(data)} bytes)")
                continue
            left, right = at(width // 4, height // 2), at(3 * width // 4, height // 2)
            red = left[0] > 200 and left[1] < 60 and left[2] < 60
            blue = right[2] > 200 and right[0] < 60 and right[1] < 60
            if red and blue:
                results.append(f"vlc decoded {name} and saved a {width}x{height} frame as PNG: left {left}, right {right}")
            else:
                gaps.append(f"{name}: frame colours wrong: left {left}, right {right}")
        unknown = sorted(set(re.findall(r"unknown system call \d+", g.out.decode(errors="replace"))))
        if unknown:
            gaps.append("kernel said: " + ", ".join(unknown))
        r.ok("pkg remove vlc vlc-bin", ["Removed vlc.", "Removed vlc-bin."], seconds=300)
        r.ok("test ! -e /usr/bin/vlc && test ! -e /Packages/vlc.app && echo gone", ["gone"])
        g.finish()
    finally:
        g.close()
        httpd.shutdown()
    print("PASS" if not gaps else "PARTIAL")
    for line in results:
        print(f"  ok: {line}")
    for line in gaps:
        print(f"  NOT WORKING YET: {line}")
    if not results or not any("PNG" in x or "WAV" in x for x in results):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
