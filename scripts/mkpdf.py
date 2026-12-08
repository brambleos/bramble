#!/usr/bin/env python3
import argparse
import zlib

PALETTE = [
    (0.86, 0.24, 0.21),
    (0.20, 0.66, 0.38),
    (0.22, 0.36, 0.80),
    (0.90, 0.78, 0.20),
    (0.58, 0.30, 0.78),
    (0.30, 0.78, 0.80),
]


def checkerboard():
    rows = bytearray()
    for y in range(8):
        for x in range(8):
            if (x + y) % 2 == 0:
                rows += b"\xff\x00\x00"
            else:
                rows += b"\x00\x00\xff"
    return bytes(rows)


def page_content(k, n):
    r, g, b = PALETTE[(k - 1) % len(PALETTE)]
    ops = []
    ops.append("%.3f %.3f %.3f rg" % (r, g, b))
    ops.append("100 100 220 120 re f")
    if k == 2:
        ops.append("q 200 0 0 200 60 480 cm /Im2 Do Q")
    ops.append("0 0 0 RG")
    ops.append("4 w")
    ops.append("50 50 m 545 400 l S")
    ops.append("0 0 0 rg")
    ops.append("BT /F1 48 Tf 60 750 Td (Page %d of %d) Tj ET" % (k, n))
    if k == 1:
        ops.append("BT /F1 24 Tf 60 700 Td (Bramble PDF test) Tj ET")
    return ("\n".join(ops) + "\n").encode("ascii")


def stream_body(dictionary, data):
    return (dictionary + "\nstream\n").encode("ascii") + data + b"\nendstream"


def build(n):
    page_ids = {}
    content_ids = {}
    image_id = None
    num = 4
    for k in range(1, n + 1):
        page_ids[k] = num
        num += 1
        content_ids[k] = num
        num += 1
        if k == 2:
            image_id = num
            num += 1
    total = num - 1
    page_of = {v: k for k, v in page_ids.items()}
    content_of = {v: k for k, v in content_ids.items()}

    out = bytearray(b"%PDF-1.4\n")
    offsets = [0]

    def emit(num, body):
        nonlocal out
        offsets.append(len(out))
        out += b"%d 0 obj\n" % num
        out += body
        out += b"\nendobj\n"

    for num in range(1, total + 1):
        if num == 1:
            body = b"<< /Type /Catalog /Pages 2 0 R >>"
        elif num == 2:
            kids = " ".join("%d 0 R" % page_ids[k] for k in range(1, n + 1))
            body = ("<< /Type /Pages /Kids [%s] /Count %d >>" % (kids, n)).encode("ascii")
        elif num == 3:
            body = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"
        elif num in page_of:
            k = page_of[num]
            if k == 2:
                res = "/XObject << /Im2 %d 0 R >> /Font << /F1 3 0 R >>" % image_id
            else:
                res = "/Font << /F1 3 0 R >>"
            body = ("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << %s >> /Contents %d 0 R >>"
                    % (res, content_ids[k])).encode("ascii")
        elif num == image_id:
            data = zlib.compress(checkerboard(), 9)
            body = stream_body(
                "<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /Length %d >>" % len(data),
                data)
        else:
            data = zlib.compress(page_content(content_of[num], n), 9)
            body = stream_body("<< /Length %d /Filter /FlateDecode >>" % len(data), data)
        emit(num, body)

    xref_offset = len(out)
    out += b"xref\n"
    out += ("0 %d\n" % (total + 1)).encode("ascii")
    out += b"0000000000 65535 f \n"
    for num in range(1, total + 1):
        out += ("%010d 00000 n \n" % offsets[num]).encode("ascii")
    out += b"trailer\n"
    out += ("<< /Size %d /Root 1 0 R >>\n" % (total + 1)).encode("ascii")
    out += b"startxref\n"
    out += str(xref_offset).encode("ascii")
    out += b"\n%%EOF\n"
    return bytes(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("output")
    ap.add_argument("--pages", type=int, default=3)
    args = ap.parse_args()
    if not 1 <= args.pages <= 200:
        ap.error("--pages must be between 1 and 200")
    with open(args.output, "wb") as f:
        f.write(build(args.pages))


if __name__ == "__main__":
    main()
