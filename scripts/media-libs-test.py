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

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCES = os.path.join(HERE, "media-libs")
DATA = "/usr/share/media-test"
MEDIA = ["libogg", "libvorbis", "opus", "flac", "mpg123", "dav1d", "fribidi", "libass", "libebml", "libmatroska", "libxml2", "liblua",
         "libdvbpsi", "libsamplerate", "taglib", "ffmpeg"]
DEPS = ["zlib", "libpng", "freetype", "harfbuzz", "expat", "fontconfig"]
ROUNDS = [
    ("FFmpeg", ["ffmpeg"], ["ffmpeg needs zlib."], ["zlib is needed by ffmpeg"], ["ffmpeg", "zlib"]),
    ("audio, tags, playlists, Lua and TS tables", ["libvorbis", "opus", "flac", "mpg123", "libsamplerate", "taglib", "libxml2", "liblua", "libdvbpsi"],
     ["libvorbis needs libogg.", "taglib needs zlib."], ["libogg is needed by", "zlib is needed by taglib"],
     ["libvorbis", "flac", "libogg", "opus", "mpg123", "libsamplerate", "taglib", "zlib", "libxml2", "liblua", "libdvbpsi"]),
    ("AV1, subtitles and Matroska", ["dav1d", "libass", "libmatroska"], ["libass needs freetype.", "libmatroska needs libebml."],
     ["libebml is needed by libmatroska", "zlib is needed by"],
     ["libass", "fontconfig", "harfbuzz", "freetype", "libpng", "zlib", "expat", "fribidi", "libmatroska", "libebml", "dav1d"]),
]
PROGRAMS = [
    ("ffdecode", "ffdecode.c", "gcc", "-lavformat -lavcodec -lswscale -lswresample -lavutil -lz -lm -latomic -pthread"),
    ("audio", "audio.c", "gcc", "-I/usr/include/opus -lvorbisenc -lvorbisfile -lvorbis -lopus -lFLAC -logg -lmpg123 -lsamplerate -lm"),
    ("av1", "av1.c", "gcc", "-ldav1d -pthread"),
    ("subs", "subs.c", "gcc", "-lass -lharfbuzz -lfribidi -lfontconfig -lfreetype -lexpat -lpng16 -lz -lm -pthread"),
    ("mkv", "mkv.cc", "g++", "-lmatroska -lebml"),
    ("xspf", "xspf.c", "gcc", "-I/usr/include/libxml2 -lxml2 -lm"),
    ("lua", "lua.c", "gcc", "-llua -lm"),
    ("dvbpsi", "dvbpsi.c", "gcc", "-ldvbpsi"),
    ("tags", "tags.c", "gcc", "-I/usr/include/taglib -ltag_c -ltag -lz -lstdc++ -lm"),
]
PLAYLIST = """<?xml version="1.0" encoding="UTF-8"?>
<playlist version="1" xmlns="http://xspf.org/ns/0/" xmlns:vlc="http://www.videolan.org/vlc/playlist/ns/0/">
  <title>Bramble media test</title>
  <trackList>
    <track><location>file:///usr/share/media-test/clip.mkv</location><title>Test pattern (Matroska)</title><duration>2000</duration></track>
    <track><location>file:///usr/share/media-test/tone.mp3</location><title>Tone &amp; tag</title><duration>2000</duration></track>
    <track><location>file:///usr/share/media-test/clip.ivf</location><title>AV1 pattern</title><duration>1000</duration></track>
  </trackList>
</playlist>
"""


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")
libs = load("libstest", "libs-test.py")


def fnv(data, h=0xCBF29CE484222325):
    for b in data:
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def ffmpeg(*args):
    done = subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-v", "error", "-y", *args], capture_output=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: host ffmpeg {' '.join(args)}: {done.stderr.decode(errors='replace')}")
    return done.stdout


def encoders():
    out = subprocess.run(["ffmpeg", "-hide_banner", "-encoders"], capture_output=True, text=True).stdout
    return {line.split()[1] for line in out.splitlines() if line.startswith(" ") and len(line.split()) > 1}


def decoded(path, width, height):
    raw = ffmpeg("-i", path, "-map", "0:v:0", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-")
    size = width * height + 2 * ((width + 1) // 2) * ((height + 1) // 2)
    return len(raw) // size, f"{fnv(raw):016x}"


def vint(data, at, keep):
    first = data[at]
    length = 1
    while length <= 8 and not first & (0x80 >> (length - 1)):
        length += 1
    value = first if keep else first & (0xFF >> length)
    for b in data[at + 1:at + length]:
        value = value << 8 | b
    unknown = not keep and value == (1 << (7 * length)) - 1
    return value, at + length, unknown


def ebml(data, start, end):
    at = start
    while at < end:
        ident, at, _ = vint(data, at, True)
        size, at, unknown = vint(data, at, False)
        stop = end if unknown else at + size
        yield ident, at, stop
        at = stop


def matroska(path):
    data = open(path, "rb").read()
    doctype, tracks, codecs, clusters, blocks, keys = "", 0, [], 0, 0, 0
    for ident, at, stop in ebml(data, 0, len(data)):
        if ident == 0x1A45DFA3:
            for i, a, s in ebml(data, at, stop):
                if i == 0x4282:
                    doctype = data[a:s].decode()
        elif ident == 0x18538067:
            for i, a, s in ebml(data, at, stop):
                if i == 0x1654AE6B:
                    for entry, ea, es in ebml(data, a, s):
                        if entry == 0xAE:
                            tracks += 1
                            codecs += [data[ca:cs].decode() for c, ca, cs in ebml(data, ea, es) if c == 0x86]
                elif i == 0x1F43B675:
                    clusters += 1
                    for b, ba, bs in ebml(data, a, s):
                        if b == 0xA3:
                            blocks += 1
                            _, after, _ = vint(data, ba, False)
                            keys += 1 if data[after + 2] & 0x80 else 0
                        elif b == 0xA0:
                            blocks += 1
    return f"doctype {doctype} tracks {tracks} codecs {','.join(codecs)} clusters {clusters} blocks {blocks} keyframes {keys}"


def transport(path):
    data = open(path, "rb").read()

    def section(pid):
        for at in range(0, len(data) - 187, 188):
            p = data[at:at + 188]
            if ((p[1] & 0x1F) << 8 | p[2]) == pid and p[1] & 0x40:
                skip = 4 + (1 + p[4] if p[3] & 0x20 else 0)
                body = p[skip + 1 + p[skip]:]
                return body[:3 + ((body[1] & 0x0F) << 8 | body[2])]
        raise SystemExit(f"FAIL: no section on PID {pid} in {path}")

    pat = section(0)
    entries = [(pat[i] << 8 | pat[i + 1], (pat[i + 2] & 0x1F) << 8 | pat[i + 3]) for i in range(8, len(pat) - 4, 4)]
    program, pmt_pid = next((n, p) for n, p in entries if n)
    pmt = section(pmt_pid)
    at = 12 + ((pmt[10] & 0x0F) << 8 | pmt[11])
    streams = []
    while at < len(pmt) - 4:
        streams.append(f"0x{pmt[at]:02x}@{(pmt[at + 1] & 0x1F) << 8 | pmt[at + 2]}")
        at += 5 + ((pmt[at + 3] & 0x0F) << 8 | pmt[at + 4])
    return f"program {program} pmt {pmt_pid} streams {len(streams)} {','.join(streams)}"


def media(out):
    have = encoders()
    notes = []
    video = ["-c:v", "libx264", "-preset", "veryfast", "-g", "15", "-bf", "2"] if "libx264" in have else ["-c:v", "ffv1"]
    if "libx264" not in have:
        notes.append("the host ffmpeg has no libx264, so the test clip is FFV1")
    sine = "sine=frequency=440:sample_rate=48000:duration=2"
    ffmpeg("-f", "lavfi", "-i", "testsrc2=size=176x144:rate=15:duration=2", "-f", "lavfi", "-i", sine, *video, "-pix_fmt", "yuv420p",
           "-c:a", "aac", "-b:a", "64k", "-ac", "1", os.path.join(out, "clip.mp4"))
    ffmpeg("-i", os.path.join(out, "clip.mp4"), "-c", "copy", os.path.join(out, "clip.mkv"))
    ffmpeg("-i", os.path.join(out, "clip.mp4"), "-c", "copy", "-f", "mpegts", os.path.join(out, "clip.ts"))
    av1 = next((e for e in ("libsvtav1", "libaom-av1", "librav1e") if e in have), None)
    if av1:
        ffmpeg("-f", "lavfi", "-i", "testsrc2=size=128x96:rate=10:duration=1", "-c:v", av1, "-pix_fmt", "yuv420p", "-g", "5",
               *(["-preset", "12"] if av1 == "libsvtav1" else ["-cpu-used", "8"] if av1 == "libaom-av1" else []), os.path.join(out, "clip.ivf"))
    else:
        notes.append("the host ffmpeg has no AV1 encoder, so dav1d is not tested")
    audio = ["-c:a", "libmp3lame", "-b:a", "64k"] if "libmp3lame" in have else ["-c:a", "mp2", "-b:a", "96k"]
    ffmpeg("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=2", "-ac", "1", *audio, "-id3v2_version", "3",
           "-metadata", "title=Bramble Tone", "-metadata", "artist=Bramble", "-metadata", "album=Media test", os.path.join(out, "tone.mp3"))
    open(os.path.join(out, "playlist.xspf"), "w").write(PLAYLIST)
    for _, file, _, _ in PROGRAMS:
        shutil.copy(os.path.join(SOURCES, file), out)
    frames, digest = decoded(os.path.join(out, "clip.mp4"), 176, 144)
    expect = {
        "frames": frames,
        "fnv": digest,
        "mkv": matroska(os.path.join(out, "clip.mkv")),
        "ts": transport(os.path.join(out, "clip.ts")),
        "vcodec": "h264" if "libx264" in have else "ffv1",
        "mp3": "libmp3lame" in have,
    }
    if av1:
        expect["av1"] = decoded(os.path.join(out, "clip.ivf"), 128, 96)
        raw = open(os.path.join(out, "clip.ivf"), "rb").read()
        at, packets = struct.unpack_from("<H", raw, 6)[0], 0
        while at + 12 <= len(raw):
            at += 12 + struct.unpack_from("<I", raw, at)[0]
            packets += 1
        expect["av1packets"] = packets
    return expect, notes


def main():
    tools, pkgs, cpio, qemu = sys.argv[1], os.path.abspath(sys.argv[2]), sys.argv[3], sys.argv[4:]
    if not shutil.which("ffmpeg"):
        raise SystemExit("FAIL: the test clips are made with ffmpeg on the host; install it first")
    names = MEDIA + DEPS
    missing = [n for n in names if not os.path.exists(os.path.join(pkgs, f"{n}.pkg"))]
    if missing:
        raise SystemExit(f"FAIL: no package for {', '.join(missing)} in {pkgs}; run make media-libs")
    versions = {n: open(os.path.join(pkgs, f"{n}.version")).read().strip() for n in names}
    work = tempfile.mkdtemp(prefix="bramble-media-")
    data = os.path.join(work, "media-test")
    os.makedirs(data)
    expect, notes = media(data)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{tools}", f"usr/share/media-test=@{data}"], check=True)
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    published = [(n, versions[n], os.path.join(pkgs, f"{n}.pkg")) for n in names]
    libs.publish(work, root, key, published, 100)
    files = sorted({p for n in MEDIA for p in libs.tree_of(os.path.join(pkgs, f"{n}.pkg"))})
    httpd = net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    results = []
    programs = {name: (file, cc, flags) for name, file, cc, flags in PROGRAMS}
    built = []
    r = None

    def build(name):
        file, cc, flags = programs[name]
        start = time.time()
        r.ok(f"cd /root && {cc} -O2 -Wall -s -o {name} {DATA}/{file} {flags}", why=f"{cc} could not build {name}", seconds=900)
        built.append(f"{name} {time.time() - start:.0f} s")

    def ffmpeg_checks():
        build("ffdecode")
        mp4 = f"frames {expect['frames']} fnv {expect['fnv']}"
        vcodec = expect["vcodec"]
        text = r.ok(f"/root/ffdecode {DATA}/clip.mp4", [f"demuxer mov,mp4,m4a,3gp,3g2,mj2 video {vcodec} 176x144 {mp4}", "audio aac samples", "tone 440",
                                                       f"avcodec {versions['ffmpeg']}"], seconds=300)
        rgb = re.search(r"rgb (\d+)", text).group(1)
        r.ok(f"/root/ffdecode {DATA}/clip.mkv", [f"demuxer matroska,webm video {vcodec} 176x144 {mp4}", "tone 440"], seconds=300)
        r.ok(f"/root/ffdecode {DATA}/clip.ts", [f"demuxer mpegts video {vcodec} 176x144 {mp4}", "tone 440"], seconds=300)
        r.ok("rm /root/ffdecode")
        results.append(f"FFmpeg {versions['ffmpeg']} demuxed MP4, Matroska and MPEG-TS, decoded {expect['frames']} {vcodec} frames bit-exactly "
                       f"(FNV-1a {expect['fnv']}, the same as the host's FFmpeg), scaled one to RGB (mean {rgb}) and resampled AAC to a 440 Hz tone")

    def audio_checks():
        build("audio")
        text = r.ok("/root/audio", ["vorbis ok", "opus ok", "flac ok", "identical", "mpg123 ok", "samplerate ok", "audio failures 0"], seconds=300)
        detail = {k: re.search(rf"^{k} ok ([^\r\n]*)", text, re.M).group(1) for k in ("vorbis", "opus", "flac", "mpg123")}
        r.ok("rm /root/audio")
        results.append(f"audio: Vorbis encoded and decoded a 440 Hz tone through Ogg ({detail['vorbis']}), Opus ({detail['opus']}), "
                       f"FLAC round-tripped it bit for bit, mpg123 decoded the host's {'MP3' if expect['mp3'] else 'MP2'} ({detail['mpg123']}), "
                       "libsamplerate converted 48 to 44.1 kHz")
        build("tags")
        r.ok("/root/tags", ['title "Bramble Tone" artist "Bramble" album "Media test" length 2 s rate 44100 channels 1'])
        r.ok("rm /root/tags")
        results.append("TagLib read the ID3v2 tags and audio properties of the MP3")
        build("xspf")
        r.ok("/root/xspf", ["playlist \"Bramble media test\" tracks 3", "track 2 Tone & tag file:///usr/share/media-test/tone.mp3", "total 5000 ms"])
        r.ok("rm /root/xspf")
        results.append("libxml2 parsed an XSPF playlist with XPath (3 tracks, 5000 ms)")
        build("lua")
        r.ok("/root/lua", ["Lua 5.4 | 1,4,9,16,25,36,49,64,81,100 | VLC LUA ON BRAMBLE | 42 | 1.4142"])
        r.ok("rm /root/lua")
        results.append("Lua ran a script calling back into C")
        build("dvbpsi")
        r.ok("/root/dvbpsi", [expect["ts"]])
        r.ok("rm /root/dvbpsi")
        results.append(f"libdvbpsi decoded the PAT and PMT of the MPEG-TS file: {expect['ts']}")

    def video_checks():
        if "av1" in expect:
            build("av1")
            frames, digest = expect["av1"]
            r.ok("/root/av1", [f"dav1d {versions['dav1d']} packets {expect['av1packets']} frames {frames} 128x96 fnv {digest}"], seconds=300)
            r.ok("rm /root/av1")
            results.append(f"dav1d decoded {frames} AV1 frames from an IVF file bit-exactly (FNV-1a {digest})")
        r.ok("cat /usr/lib/pkgconfig/libass.pc", ["Requires.private:", "fribidi", "harfbuzz", "fontconfig"])
        build("subs")
        text = r.ok("/root/subs", ["libass", "fontconfig images"], seconds=300)
        box = re.search(r"images \d+ covered \d+ box \S+", text).group(0)
        font = re.search(r"fontselect: \(([^)]*)\) -> (\S+)", text)
        r.ok("/root/subs embedded", ["libass", "embedded images"], seconds=300)
        r.ok("rm /root/subs")
        results.append(f"libass rendered a subtitle line through fontconfig ({box}{', font ' + font.group(2).rstrip(',') if font else ''}) and with an embedded font")
        build("mkv")
        r.ok("/root/mkv", [expect["mkv"]], seconds=120)
        r.ok("rm /root/mkv")
        results.append(f"libmatroska read the Matroska file: {expect['mkv']}")

    headers = {
        "ffmpeg": "/usr/include/libavcodec/avcodec.h /usr/lib/libavcodec.a /usr/lib/libswresample.a /usr/lib/pkgconfig/libavformat.pc",
        "libvorbis": "/usr/include/vorbis/vorbisenc.h", "opus": "/usr/include/opus/opus.h", "flac": "/usr/include/FLAC/stream_decoder.h",
        "mpg123": "/usr/include/mpg123.h", "libsamplerate": "/usr/include/samplerate.h", "taglib": "/usr/include/taglib/tag_c.h",
        "libxml2": "/usr/include/libxml2/libxml/parser.h", "liblua": "/usr/include/lua.h /usr/lib/pkgconfig/lua.pc", "libdvbpsi": "/usr/include/dvbpsi/dvbpsi.h",
        "dav1d": "/usr/include/dav1d/dav1d.h", "libass": "/usr/include/ass/ass.h", "libmatroska": "/usr/include/matroska/KaxSegment.h /usr/lib/libmatroska.a",
    }
    checks = [ffmpeg_checks, audio_checks, video_checks]
    gone = [("ls /usr/lib/libavcodec.a", 2), ("cd /root && gcc -O2 -o again /usr/share/media-test/lua.c -llua -lm", 1), ("ls /usr/include/matroska", 2)]
    timings = []
    for (title, asked, needs, refused, order), check, after in zip(ROUNDS, checks, gone):
        g = net.Guest(qemu)
        g.deadline = time.time() + 1200
        r = libs.Run(g)
        try:
            g.login()
            start = time.time()
            r.ok("find /usr | sort > /root/before.txt")
            r.ok(f"pkg repo {url} {public}", ["Repository set."])
            r.ok("pkg update", [f"{len(published)} packages (serial 100)"])
            every = sorted(order)
            pulled = sorted(set(every) - set(asked))
            r.ok(f"pkg install {' '.join(asked)}", [f"Installed {n} {versions[n]}." for n in every] + needs, f"pkg install for {title}", 900)
            r.ok("ls " + " ".join(headers[n] for n in asked))
            r.ok("ls /usr/share/licenses", [n for n in every if n in MEDIA])
            check()
            r.ok("pkg verify", [f"{len(every)} checked, 0 damaged."], seconds=300)
            for line in refused:
                r.ok(f"pkg remove {line.split()[0]}", [line], status=1)
            r.ok(f"pkg remove {' '.join(order)}", [f"Removed {n}." for n in order], seconds=600)
            r.ok("pkg installed", ["No packages are installed."])
            r.ok(after[0], status=after[1])
            r.ok("find /usr | sort > /root/after.txt; cmp /root/before.txt /root/after.txt", why="/usr is not back to what it was before the installs")
            timings.append(f"{time.time() - start:.0f} s")
            g.finish()
        finally:
            g.close()
        results.append(f"{title}: pkg install {' '.join(asked)} also installed {', '.join(pulled)}; pkg verify found all {len(every)} intact; "
                       f"pkg remove refused {', '.join(l.split()[0] for l in refused)} while needed, then removed all {len(every)} and /usr was as before")
    httpd.shutdown()
    results.insert(0, "the native gcc on Bramble compiled and linked " + ", ".join(built))
    results.append(f"the {len(files)} files of the media packages were removed each time; sessions took {', '.join(timings)} of the test kernel's 90")
    print("\nPASS:\n- " + "\n- ".join(results + notes))
    return 0


if __name__ == "__main__":
    sys.exit(main())
