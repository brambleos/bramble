#!/usr/bin/env python3
# The Archive Utility end to end: build archives on the host, put them and the published
# archive tools beside archive.app in an initrd, boot Bramble and extract through the app's
# windowless mode — the same code path a double-click in Files uses, minus the window. The
# refusals are checked too: a folder that is already there is never touched, a ZIP entry
# that tries to climb out cannot, and a missing tool or an unknown file says what is wrong.
#
#   python3 -I scripts/archive-test.py ARCHIVE.app APPS_DIR OUT.cpio <qemu and its arguments, as the Makefile passes them>
import importlib.util
import gzip
import io
import os
import shutil
import subprocess
import sys
import tarfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

TIMEOUT = 300
ROOT_TEXT = b"bramble archive test\n"
ONE_TEXT = b"one\n"
TWO_TEXT = b"two\n"
BACKENDS = ["bsdunzip.app", "unzip.app", "bsdtar.app", "tar.app", "gzip.app"]


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def make_archives(stage):
    def write(name, data):
        with open(os.path.join(stage, name), "wb") as f:
            f.write(data)

    # A ZIP with a nested folder, one stored and one deflated entry.
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("root.txt", ROOT_TEXT)
        z.writestr(zipfile.ZipInfo("a/one.txt"), ONE_TEXT)
        info = zipfile.ZipInfo("b/two.txt")
        info.compress_type = zipfile.ZIP_DEFLATED
        z.writestr(info, TWO_TEXT)
    write("test.zip", buf.getvalue())

    # A ZIP entry that tries to climb out of the folder it is extracted into.
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("../evil.txt", b"escaped\n")
        z.writestr("ok.txt", b"ok\n")
    write("evil.zip", buf.getvalue())

    def tar_bytes(mode):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode=mode) as t:
            for arc, data in (("root.txt", ROOT_TEXT), ("a/one.txt", ONE_TEXT), ("b/two.txt", TWO_TEXT)):
                info = tarfile.TarInfo(arc)
                info.size = len(data)
                t.addfile(info, io.BytesIO(data))
        return buf.getvalue()

    write("test.tar", tar_bytes("w"))
    write("test.tar.gz", tar_bytes("w:gz"))
    # A tarball wearing a .gz name: the app has to look inside and notice.
    write("mystery.gz", tar_bytes("w:gz"))
    write("plain.gz", gzip.compress(b"hello gz\n"))


def main():
    archive_app = os.path.abspath(sys.argv[1])
    apps_dir = os.path.abspath(sys.argv[2])
    cpio = os.path.abspath(sys.argv[3])
    qemu = sys.argv[4:]
    if not os.path.isfile(archive_app):
        sys.exit(f"FAIL: {archive_app} is missing; build it with bramble-app first")
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    shutil.copy(archive_app, stage)
    missing = [b for b in BACKENDS if not os.path.isfile(os.path.join(apps_dir, b))]
    if missing:
        sys.exit(f"FAIL: the archive tools are missing from {apps_dir}: {', '.join(missing)}; run make archivers")
    for backend in BACKENDS:
        shutil.copy(os.path.join(apps_dir, backend), stage)
    make_archives(stage)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps={stage}"], check=True)

    net = load("nettest", "net-test.py")
    net.TIMEOUT = TIMEOUT
    g = net.Guest(qemu)
    try:
        g.login()
        # ZIP through bsdunzip, the preferred extractor, into a folder given on the command line.
        text = g.run("archive.app --extract /Applications/test.zip /root/out1; echo rc-$?", "rc-0", "the ZIP did not extract", 90)
        if "bsdunzip" not in text:
            g.fail(f"the ZIP was not extracted with bsdunzip: {text}")
        g.run("cat /root/out1/root.txt", "bramble archive test", "root.txt did not come out of the ZIP")
        g.run("cat /root/out1/a/one.txt", "one", "the nested file did not come out of the ZIP")
        g.run("cat /root/out1/b/two.txt", "two", "the deflated file did not come out of the ZIP")
        # tar, tar.gz and a tarball wearing a .gz name all go through bsdtar.
        for archive, dest in (("test.tar", "/root/out2"), ("test.tar.gz", "/root/out3"), ("mystery.gz", "/root/out4")):
            text = g.run(f"archive.app --extract /Applications/{archive} {dest}; echo rc-$?", "rc-0", f"{archive} did not extract", 90)
            if "bsdtar" not in text:
                g.fail(f"{archive} was not extracted with bsdtar: {text}")
            g.run(f"cat {dest}/root.txt", "bramble archive test", f"{archive}: root.txt did not come out")
        # A single squeezed file: gzip writes it where asked, keeping its content.
        text = g.run("archive.app --extract /Applications/plain.gz /root/hello.txt; echo rc-$?", "rc-0", "the gzip file did not decompress", 90)
        if "with gzip" not in text:
            g.fail(f"the gzip file was not decompressed with gzip: {text}")
        g.run("cat /root/hello.txt", "hello gz", "the decompressed file does not hold the original text")
        # An entry that tries to climb out must not land outside the folder, whatever the tool does with it.
        g.run("archive.app --extract /Applications/evil.zip /root/out5; echo rc-$?", "rc-", "the evil ZIP did not finish", 90)
        g.run("test -e /root/evil.txt; echo slip-$?", "slip-1", "a ZIP entry escaped the extraction folder")
        # Refusals: an existing folder, a folder that cannot be made, an unknown file, a missing one.
        text = g.run("archive.app --extract /Applications/test.zip /root/out1; echo rc-$?", "rc-1", "extracting over an existing folder was allowed", 90)
        if "already exists" not in text:
            g.fail(f"the refusal did not explain itself: {text}")
        text = g.run("archive.app --extract /Applications/test.zip; echo rc-$?", "rc-1", "extracting into /Applications was allowed", 90)
        if "cannot create" not in text:
            g.fail(f"the sandbox refusal did not explain itself: {text}")
        g.run("echo hi > /root/x.txt; archive.app --extract /root/x.txt; echo rc-$?", "rc-1", "a plain text file was treated as an archive", 90)
        g.run("archive.app --extract /Applications/nope.zip; echo rc-$?", "rc-1", "a missing archive was not refused", 90)
        print("\nPASS: the Archive Utility extracts ZIP, tar, tar.gz and gzip through the published tools, refuses to touch what is already there, and keeps a climbing ZIP entry inside the folder")
        g.finish()
    finally:
        g.close()


if __name__ == "__main__":
    main()