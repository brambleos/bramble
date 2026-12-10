#!/usr/bin/env python3
import base64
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
LIBS = ["zlib", "libffi", "expat", "libpng", "libjpeg-turbo", "freetype", "fontconfig", "harfbuzz", "libwebp"]
ASKED = ["fontconfig", "harfbuzz", "libwebp", "libjpeg-turbo", "libffi"]
FONT = "/System/Library/Fonts/UI-Regular.ttf"
CRC_TEXT = b"Bramble packs libraries"


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")

ZPNG = r"""#include <png.h>
#include <zlib.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(void) {
    const char *msg = "Bramble packs libraries";
    printf("zlib %s crc %08lx\n", zlibVersion(), crc32(0, (const Bytef *)msg, strlen(msg)));
    unsigned char packed[128], back[64];
    uLongf plen = sizeof packed, blen = sizeof back;
    if (compress(packed, &plen, (const Bytef *)msg, strlen(msg)) != Z_OK || uncompress(back, &blen, packed, plen) != Z_OK || blen != strlen(msg) || memcmp(back, msg, blen)) return 1;
    printf("zlib round trip ok\n");
    png_image img;
    memset(&img, 0, sizeof img);
    img.version = PNG_IMAGE_VERSION;
    if (!png_image_begin_read_from_file(&img, "/root/host.png")) { printf("png read: %s\n", img.message); return 2; }
    img.format = PNG_FORMAT_RGBA;
    unsigned char *px = malloc(PNG_IMAGE_SIZE(img));
    if (!png_image_finish_read(&img, NULL, px, 0, NULL)) { printf("png finish: %s\n", img.message); return 3; }
    printf("png %s host %ux%u", png_libpng_ver, img.width, img.height);
    for (unsigned i = 0; i < img.width * img.height; i++) printf(" %02x%02x%02x%02x", px[4 * i], px[4 * i + 1], px[4 * i + 2], px[4 * i + 3]);
    printf("\n");
    static unsigned char grad[16 * 8 * 4], again[16 * 8 * 4];
    for (int i = 0; i < 16 * 8; i++) { grad[4 * i] = i; grad[4 * i + 1] = 255 - i; grad[4 * i + 2] = i * 2; grad[4 * i + 3] = 255; }
    png_image out;
    memset(&out, 0, sizeof out);
    out.version = PNG_IMAGE_VERSION;
    out.width = 16;
    out.height = 8;
    out.format = PNG_FORMAT_RGBA;
    if (!png_image_write_to_file(&out, "/root/out.png", 0, grad, 0, NULL)) return 4;
    png_image in;
    memset(&in, 0, sizeof in);
    in.version = PNG_IMAGE_VERSION;
    if (!png_image_begin_read_from_file(&in, "/root/out.png")) return 5;
    in.format = PNG_FORMAT_RGBA;
    if (!png_image_finish_read(&in, NULL, again, 0, NULL) || memcmp(again, grad, sizeof grad)) return 6;
    printf("png round trip 16x8 ok\n");
    return 0;
}
"""

JPEG = r"""#include <stdio.h>
#include <stdlib.h>
#include <jpeglib.h>
static int decode(const char *path, int *w, int *h, unsigned char **rgb) {
    FILE *f = fopen(path, "rb");
    if (!f) return 0;
    struct jpeg_decompress_struct d;
    struct jpeg_error_mgr e;
    d.err = jpeg_std_error(&e);
    jpeg_create_decompress(&d);
    jpeg_stdio_src(&d, f);
    jpeg_read_header(&d, TRUE);
    d.out_color_space = JCS_RGB;
    jpeg_start_decompress(&d);
    *w = d.output_width;
    *h = d.output_height;
    *rgb = malloc((size_t)*w * *h * 3);
    while (d.output_scanline < d.output_height) {
        unsigned char *row = *rgb + (size_t)d.output_scanline * *w * 3;
        jpeg_read_scanlines(&d, &row, 1);
    }
    jpeg_finish_decompress(&d);
    jpeg_destroy_decompress(&d);
    fclose(f);
    return 1;
}
int main(void) {
    int w, h;
    unsigned char *rgb;
    if (!decode("/root/host.jpg", &w, &h, &rgb)) return 1;
    unsigned char *l = rgb + ((size_t)(h / 2) * w + 2) * 3, *r = rgb + ((size_t)(h / 2) * w + w - 3) * 3;
    printf("jpeg %d host %dx%d left %s right %s\n", LIBJPEG_TURBO_VERSION_NUMBER, w, h,
        l[0] > 200 && l[1] < 70 && l[2] < 70 ? "red" : "other", r[2] > 200 && r[0] < 70 && r[1] < 70 ? "blue" : "other");
    static unsigned char gray[32 * 8];
    for (int i = 0; i < 32 * 8; i++) gray[i] = (i % 32) * 8;
    FILE *f = fopen("/root/out.jpg", "wb");
    if (!f) return 2;
    struct jpeg_compress_struct c;
    struct jpeg_error_mgr e;
    c.err = jpeg_std_error(&e);
    jpeg_create_compress(&c);
    jpeg_stdio_dest(&c, f);
    c.image_width = 32;
    c.image_height = 8;
    c.input_components = 1;
    c.in_color_space = JCS_GRAYSCALE;
    jpeg_set_defaults(&c);
    jpeg_set_quality(&c, 95, TRUE);
    jpeg_start_compress(&c, TRUE);
    while (c.next_scanline < c.image_height) {
        JSAMPROW row = gray + c.next_scanline * 32;
        jpeg_write_scanlines(&c, &row, 1);
    }
    jpeg_finish_compress(&c);
    jpeg_destroy_compress(&c);
    fclose(f);
    if (!decode("/root/out.jpg", &w, &h, &rgb) || w != 32 || h != 8) return 3;
    int worst = 0;
    for (int i = 0; i < 32 * 8; i++) {
        int d = rgb[3 * i] - gray[i];
        if (d < 0) d = -d;
        if (d > worst) worst = d;
    }
    printf("jpeg round trip 32x8 worst %d %s\n", worst, worst < 16 ? "ok" : "BAD");
    return worst < 16 ? 0 : 4;
}
"""

FT = r"""#include <ft2build.h>
#include FT_FREETYPE_H
#include <stdio.h>
int main(void) {
    FT_Library lib;
    FT_Face face;
    FT_Int a, b, c;
    if (FT_Init_FreeType(&lib)) return 1;
    FT_Library_Version(lib, &a, &b, &c);
    if (FT_New_Face(lib, "FONT", 0, &face)) return 2;
    FT_Set_Pixel_Sizes(face, 0, 32);
    if (FT_Load_Char(face, 'B', FT_LOAD_RENDER)) return 3;
    FT_Bitmap *bm = &face->glyph->bitmap;
    int ink = 0;
    for (unsigned y = 0; y < bm->rows; y++)
        for (unsigned x = 0; x < bm->width; x++)
            if (bm->buffer[y * bm->pitch + x] > 128) ink++;
    for (unsigned y = 0; y < bm->rows; y += 3) {
        for (unsigned x = 0; x < bm->width; x++) putchar(bm->buffer[y * bm->pitch + x] > 128 ? '#' : '.');
        putchar('\n');
    }
    printf("freetype %d.%d.%d family %s glyph B %ux%u ink %d\n", a, b, c, face->family_name, bm->width, bm->rows, ink);
    return ink > 50 ? 0 : 4;
}
""".replace("FONT", FONT)

HB = r"""#include <hb.h>
#include <hb-ft.h>
#include <stdio.h>
static unsigned shape(hb_font_t *font, const char *text, int *advance) {
    hb_buffer_t *buf = hb_buffer_create();
    hb_buffer_add_utf8(buf, text, -1, 0, -1);
    hb_buffer_guess_segment_properties(buf);
    hb_shape(font, buf, NULL, 0);
    unsigned n;
    hb_glyph_position_t *pos = hb_buffer_get_glyph_positions(buf, &n);
    *advance = 0;
    for (unsigned i = 0; i < n; i++) *advance += pos[i].x_advance;
    hb_buffer_destroy(buf);
    return n;
}
int main(void) {
    FT_Library lib;
    FT_Face face;
    if (FT_Init_FreeType(&lib) || FT_New_Face(lib, "FONT", 0, &face)) return 1;
    FT_Set_Char_Size(face, 0, 16 * 64, 72, 72);
    hb_font_t *ft = hb_ft_font_create_referenced(face);
    int adv_ft, adv_ot;
    unsigned n_ft = shape(ft, "Bramble", &adv_ft);
    hb_blob_t *blob = hb_blob_create_from_file("FONT");
    hb_face_t *hf = hb_face_create(blob, 0);
    hb_font_t *ot = hb_font_create(hf);
    hb_font_set_scale(ot, 16 * 64, 16 * 64);
    unsigned n_ot = shape(ot, "Bramble", &adv_ot);
    printf("harfbuzz %s glyphs %u in the font, shaped %u glyphs with freetype advance %d, %u with its own reader advance %d\n",
        hb_version_string(), hb_face_get_glyph_count(hf), n_ft, adv_ft, n_ot, adv_ot);
    return n_ft == 7 && n_ot == 7 && adv_ft > 0 && adv_ot > 0 ? 0 : 2;
}
""".replace("FONT", FONT)

FC = r"""#include <fontconfig/fontconfig.h>
#include <stdio.h>
int main(void) {
    if (!FcInit()) return 1;
    FcPattern *p = FcNameParse((const FcChar8 *)"monospace:bold");
    FcConfigSubstitute(NULL, p, FcMatchPattern);
    FcDefaultSubstitute(p);
    FcResult r;
    FcPattern *m = FcFontMatch(NULL, p, &r);
    FcChar8 *file = NULL, *family = NULL;
    if (!m || FcPatternGetString(m, FC_FILE, 0, &file) != FcResultMatch) return 2;
    FcPatternGetString(m, FC_FAMILY, 0, &family);
    FcFontSet *all = FcConfigGetFonts(NULL, FcSetSystem);
    printf("fontconfig %d fonts %d match %s family %s\n", FcGetVersion(), all ? all->nfont : -1, file, family);
    return 0;
}
"""

EXPAT = r"""#include <expat.h>
#include <stdio.h>
#include <string.h>
static int depth, elements, deepest;
static char text[64], name[64];
static void XMLCALL start(void *u, const XML_Char *el, const XML_Char **atts) {
    elements++;
    if (++depth > deepest) deepest = depth;
    for (int i = 0; atts[i]; i += 2)
        if (!strcmp(atts[i], "name")) snprintf(name, sizeof name, "%s", atts[i + 1]);
}
static void XMLCALL end(void *u, const XML_Char *el) { depth--; }
static void XMLCALL chars(void *u, const XML_Char *s, int len) {
    size_t have = strlen(text);
    if (have + len < sizeof text) { memcpy(text + have, s, len); text[have + len] = 0; }
}
int main(void) {
    const char *doc = "<?xml version=\"1.0\"?><fonts><font name=\"bramble\"><dir>/System/Library/Fonts</dir></font><font/></fonts>";
    XML_Parser p = XML_ParserCreate(NULL);
    XML_SetElementHandler(p, start, end);
    XML_SetCharacterDataHandler(p, chars);
    if (XML_Parse(p, doc, strlen(doc), 1) == XML_STATUS_ERROR) return 1;
    printf("%s elements %d depth %d name %s text %s\n", XML_ExpatVersion(), elements, deepest, name, text);
    XML_ParserFree(p);
    p = XML_ParserCreate(NULL);
    int bad = XML_Parse(p, "<a><b></a>", 10, 1) == XML_STATUS_ERROR;
    printf("expat refused bad xml: %s\n", bad ? XML_ErrorString(XML_GetErrorCode(p)) : "no");
    return bad ? 0 : 2;
}
"""

FFI = r"""#include <ffi.h>
#include <stdio.h>
#include <string.h>
struct pair { short a; double b; };
static double mix(int a, double b, long long c, unsigned char d) { return a * b + c - d; }
static struct pair swap(struct pair p) { struct pair q = { (short)(p.b), p.a }; return q; }
static void adder(ffi_cif *cif, void *ret, void **args, void *user) { *(ffi_arg *)ret = *(int *)args[0] + *(int *)args[1] + *(int *)user; }
int main(int argc, char **argv) {
    ffi_cif cif;
    ffi_type *types[] = { &ffi_type_sint, &ffi_type_double, &ffi_type_sint64, &ffi_type_uint8 };
    if (ffi_prep_cif(&cif, FFI_DEFAULT_ABI, 4, &ffi_type_double, types) != FFI_OK) return 1;
    int a = 6;
    double b = 7.5, r;
    long long c = 1000000000000LL;
    unsigned char d = 5;
    void *args[] = { &a, &b, &c, &d };
    ffi_call(&cif, FFI_FN(mix), &r, args);
    ffi_type *members[] = { &ffi_type_sshort, &ffi_type_double, NULL };
    ffi_type pair_type = { 0, 0, FFI_TYPE_STRUCT, members };
    ffi_type *one[] = { &pair_type };
    if (ffi_prep_cif(&cif, FFI_DEFAULT_ABI, 1, &pair_type, one) != FFI_OK) return 2;
    struct pair in = { 3, 9.0 }, out;
    void *pargs[] = { &in };
    ffi_call(&cif, FFI_FN(swap), &out, pargs);
    printf("ffi call %.1f struct %d %.1f\n", r, out.a, out.b);
    if (argc < 2 || strcmp(argv[1], "closure")) return 0;
    void *code;
    ffi_closure *cl = ffi_closure_alloc(sizeof(ffi_closure), &code);
    if (!cl) { printf("ffi closure: no executable memory\n"); return 3; }
    ffi_cif c2;
    ffi_type *t2[] = { &ffi_type_sint, &ffi_type_sint };
    static int extra = 100;
    if (ffi_prep_cif(&c2, FFI_DEFAULT_ABI, 2, &ffi_type_sint, t2) != FFI_OK || ffi_prep_closure_loc(cl, &c2, adder, &extra, code) != FFI_OK) return 4;
    int (*fn)(int, int) = (int (*)(int, int))code;
    printf("ffi closure %d\n", fn(20, 22));
    ffi_closure_free(cl);
    return 0;
}
"""

WEBP = r"""#include <webp/encode.h>
#include <webp/decode.h>
#include <webp/demux.h>
#include <stdio.h>
#include <string.h>
int main(void) {
    int w = 16, h = 16;
    static unsigned char px[16 * 16 * 4];
    for (int i = 0; i < w * h; i++) { px[4 * i] = (i % 16) * 16; px[4 * i + 1] = (i / 16) * 16; px[4 * i + 2] = 128; px[4 * i + 3] = 255; }
    uint8_t *lossless = NULL, *lossy = NULL;
    size_t n1 = WebPEncodeLosslessRGBA(px, w, h, w * 4, &lossless);
    size_t n2 = WebPEncodeRGBA(px, w, h, w * 4, 80, &lossy);
    int dw = 0, dh = 0, lw = 0, lh = 0;
    uint8_t *back = n1 ? WebPDecodeRGBA(lossless, n1, &dw, &dh) : NULL;
    int exact = back && dw == w && dh == h && !memcmp(back, px, sizeof px);
    int info = n2 && WebPGetInfo(lossy, n2, &lw, &lh);
    WebPData data = { lossless, n1 };
    WebPDemuxer *dmx = WebPDemux(&data);
    int frames = dmx ? (int)WebPDemuxGetI(dmx, WEBP_FF_FRAME_COUNT) : -1;
    int v = WebPGetEncoderVersion();
    printf("webp %d.%d.%d lossless %zu bytes %s, lossy %zu bytes %dx%d, frames %d\n", v >> 16, (v >> 8) & 255, v & 255, n1, exact ? "exact" : "DIFFERENT", n2, lw, lh, frames);
    return exact && info && lw == w && frames == 1 ? 0 : 1;
}
"""

PROGRAMS = [
    ("t_zpng", ZPNG, "-lpng16 -lz -lm", ""),
    ("t_jpeg", JPEG, "-ljpeg", ""),
    ("t_ft", FT, "-I/usr/include/freetype2 -lfreetype -lpng16 -lz -lm", ""),
    ("t_hb", HB, "-I/usr/include/harfbuzz -I/usr/include/freetype2 -lharfbuzz -lfreetype -lpng16 -lz -lm -pthread", ""),
    ("t_fc", FC, "-I/usr/include/freetype2 -lfontconfig -lfreetype -lexpat -lpng16 -lz -lm", ""),
    ("t_expat", EXPAT, "-lexpat", ""),
    ("t_ffi", FFI, "-lffi", ""),
    ("t_webp", WEBP, "-lwebpdemux -lwebp -lsharpyuv -lm -pthread", ""),
]


def png(width, height, pixels):
    raw = b"".join(b"\0" + bytes(sum((list(p) for p in pixels[y * width:(y + 1) * width]), [])) for y in range(height))
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")


def publish(work, root, key, packages, serial):
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        for name, version, path in packages:
            f.write(f"{name} {version} {path} Test library {name}\n")
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, root, key, str(serial)], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: pkgrepo build: {done.stdout}{done.stderr}")


def files_package(pack, work, name, version, files, depends=""):
    tree = os.path.join(work, f"tree-{name}-{version}")
    for path, data in files.items():
        os.makedirs(os.path.dirname(os.path.join(tree, path)), exist_ok=True)
        with open(os.path.join(tree, path), "wb") as f:
            f.write(data)
    out = os.path.join(work, f"{name}-{version}.pkg")
    subprocess.run([pack, "--kind", "files", tree, out, "--name", name, "--version", version] + (["--depends", depends] if depends else []), check=True, capture_output=True)
    return out


def tree_of(path):
    data = open(path, "rb").read()
    at, size = struct.unpack_from("<II", data, 52)
    return [line.split(" ", 2)[2] for line in data[at:at + size].decode().splitlines()]


class Run:
    def __init__(self, g):
        self.g = g

    def step(self, command, seconds=120):
        g = self.g
        start = len(g.out)
        g.write(command + "; echo bramble-st-$?\r")
        end = time.time() + seconds
        while time.time() < end:
            m = re.search(rb"bramble-st-(\d+)\r?\n", g.out[start:])
            if m:
                g.pump("# ", 10, start + m.end())
                return int(m.group(1)), g.out[start:start + m.start()].decode(errors="replace")
            g.pump("\x01", 0.5, len(g.out))
        g.fail(f"no result from: {command}")

    def ok(self, command, expect=(), why="", seconds=120, status=0):
        got, text = self.step(command, seconds)
        missing = [e for e in expect if e not in text]
        if got != status or missing:
            self.g.fail(f"{why or command}: status {got}, missing {missing}")
        return text

    def put(self, path, data):
        self.ok(f"rm -f {path}")
        for i in range(0, len(data), 240):
            self.ok(f"echo {base64.b64encode(data[i:i + 240]).decode()} | base64 -d >> {path}")


def main():
    pack, tools, pkgs, cpio, qemu = os.path.abspath(sys.argv[1]), sys.argv[2], os.path.abspath(sys.argv[3]), sys.argv[4], sys.argv[5:]
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{tools}"], check=True)
    versions = {n: open(os.path.join(pkgs, f"{n}.version")).read().strip() for n in LIBS}
    work = tempfile.mkdtemp(prefix="bramble-libs-")
    root = os.path.join(work, "www")
    os.makedirs(root)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    clash_sys = files_package(pack, work, "clash-sys", "1.0", {"usr/include/stdio.h": b"#error not the real one\n"})
    clash_pkg = files_package(pack, work, "clash-pkg", "1.0", {"usr/include/zlib.h": b"#error not the real one\n"})
    stage = os.path.join(work, "libffi-next")
    with tempfile.TemporaryDirectory() as unpacked:
        data = open(os.path.join(pkgs, "libffi.pkg"), "rb").read()
        at, size = struct.unpack_from("<II", data, 52)
        offset = struct.unpack_from("<I", data, 60)[0]
        files = {}
        for line in data[at:at + size].decode().splitlines():
            mode, length, path = line.split(" ", 2)
            files[path.replace("licenses/libffi/LICENSE", "licenses/libffi/LICENSE.txt")] = data[offset:offset + int(length)]
            offset += int(length)
    ffi_next = files_package(pack, stage, "libffi", versions["libffi"] + ".1", files)
    loop_a = files_package(pack, work, "loopa", "1.0", {"usr/share/loopa/a": b"a\n"})
    loop_b = files_package(pack, work, "loopb", "1.0", {"usr/share/loopb/b": b"b\n"}, "loopa")
    loop_a2 = files_package(pack, work, "loopa", "1.1", {"usr/share/loopa/a": b"a2\n"}, "loopb")
    loop_b2 = files_package(pack, work, "loopb", "1.1", {"usr/share/loopb/b/c": b"c\n"}, "loopa")
    published = [(n, versions[n], os.path.join(pkgs, f"{n}.pkg")) for n in LIBS] + [("clash-sys", "1.0", clash_sys), ("clash-pkg", "1.0", clash_pkg), ("loopa", "1.0", loop_a), ("loopb", "1.0", loop_b)]
    publish(work, root, key, published, 100)
    every = sorted({p for n in LIBS for p in tree_of(os.path.join(pkgs, f"{n}.pkg"))})
    square = [(255, 0, 0, 255), (0, 255, 0, 255), (0, 0, 255, 255), (255, 255, 255, 128)]
    halves = [((255, 0, 0, 255) if x < 8 else (0, 0, 255, 255)) for y in range(16) for x in range(16)]
    open(os.path.join(work, "halves.png"), "wb").write(png(16, 16, halves))
    jpeg = None
    if shutil.which("sips"):
        subprocess.run(["sips", "-s", "format", "jpeg", os.path.join(work, "halves.png"), "--out", os.path.join(work, "host.jpg")], check=True, capture_output=True)
        jpeg = open(os.path.join(work, "host.jpg"), "rb").read()
    httpd = net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    g = net.Guest(qemu)
    g.deadline = time.time() + 3000
    r = Run(g)
    results = []
    try:
        g.login()
        r.ok("find /usr | sort > /root/before.txt")
        r.ok(f"pkg repo {url} {public}", ["Repository set."])
        r.ok("pkg update", [f"{len(published)} packages (serial 100)"])
        text = r.ok(f"pkg install {' '.join(ASKED)}", [f"Installed {n} {versions[n]}." for n in LIBS] + ["fontconfig needs freetype.", "freetype needs zlib.", "fontconfig needs expat."], "pkg install with dependencies", 600)
        results.append(f"installed {len(ASKED)} packages, which brought in the other {len(LIBS) - len(ASKED)} as dependencies")
        r.ok("pkg installed", [f"{n} {versions[n]}" for n in LIBS])
        r.ok("ls /usr/include/png.h /usr/include/freetype2/ft2build.h /usr/include/harfbuzz/hb.h /usr/include/fontconfig/fontconfig.h /usr/include/expat.h /usr/include/ffi.h /usr/include/jpeglib.h /usr/include/webp/encode.h /usr/include/zlib.h /usr/lib/libz.a /usr/lib/libharfbuzz.a /usr/lib/pkgconfig/freetype2.pc /usr/share/fontconfig/fonts.conf")
        r.ok("ls /usr/share/licenses", LIBS)
        r.ok("cat /usr/lib/pkgconfig/harfbuzz.pc", ["Requires.private: freetype2", "Cflags: -I${includedir}/harfbuzz"])
        r.ok("pkg install clash-sys", ["/usr/include/stdio.h is already there and pkg did not put it there"], status=1)
        r.ok("pkg install clash-pkg", ["/usr/include/zlib.h belongs to zlib"], status=1)
        r.ok("head -n 1 /usr/include/zlib.h", ["zlib.h -- interface"])
        r.ok("grep -q 'not the real one' /usr/include/stdio.h", status=1)
        results.append("refused a package that would overwrite a system header or another package's file")
        r.put("/root/host.png", png(2, 2, square))
        if jpeg:
            r.put("/root/host.jpg", jpeg)
        for name, source, flags, _ in PROGRAMS:
            r.put(f"/root/{name}.c", source.encode())
        compiled = []
        for name, source, flags, _ in PROGRAMS:
            start = time.time()
            r.ok(f"cd /root && gcc -O2 -Wall -o {name} {name}.c {flags}", why=f"gcc could not build {name}", seconds=600)
            compiled.append(f"{name} {time.time() - start:.0f} s")
        results.append("gcc on Bramble compiled and linked " + ", ".join(compiled))
        crc = f"{zlib.crc32(CRC_TEXT):08x}"
        r.ok("/root/t_zpng", [f"zlib {versions['zlib']} crc {crc}", "zlib round trip ok", f"png {versions['libpng']} host 2x2 ff0000ff 00ff00ff 0000ffff ffffff80", "png round trip 16x8 ok"])
        results.append("zlib crc32 and round trip, libpng decoded a host PNG and round-tripped its own")
        if jpeg:
            major, minor, patch = (int(x) for x in versions["libjpeg-turbo"].split("."))
            r.ok("/root/t_jpeg", [f"jpeg {major * 1000000 + minor * 1000 + patch} host 16x16 left red right blue", "jpeg round trip 32x8 worst"])
            results.append("libjpeg-turbo decoded a host JPEG (red and blue halves) and round-tripped a grey ramp")
        text = r.ok("/root/t_ft", [f"freetype {versions['freetype']} family ", "glyph B"])
        results.append("freetype rendered " + re.search(r"family .* ink \d+", text).group(0))
        text = r.ok("/root/t_hb", [f"harfbuzz {versions['harfbuzz']} glyphs", "shaped 7 glyphs with freetype", "7 with its own reader"])
        results.append("harfbuzz shaped 'Bramble' through freetype and through its own font reader")
        text = r.ok("/root/t_fc", ["fontconfig 21804 fonts 10 match /System/Library/Fonts/"])
        results.append("fontconfig listed the 10 system fonts and matched monospace:bold to " + re.search(r"match [^\r\n]+", text).group(0))
        r.ok("/root/t_expat", [f"expat_{versions['expat']} elements 4 depth 3 name bramble text /System/Library/Fonts", "expat refused bad xml: mismatched tag"])
        results.append("expat parsed a document and refused a broken one")
        r.ok("/root/t_ffi", ["ffi call 1000000000040.0 struct 9 3.0"])
        results.append("libffi called a function with mixed arguments and one taking and returning a struct")
        got, text = r.step("/root/t_ffi closure", 30)
        if got == 0 and "ffi closure 142" in text:
            results.append("libffi closures work")
        else:
            results.append(f"libffi closures do not work yet (status {got}: {text.strip().splitlines()[-1] if text.strip() else 'no output'})")
        r.ok("/root/t_webp", [f"webp {versions['libwebp']} lossless", "bytes exact, lossy", "16x16, frames 1"])
        results.append("libwebp encoded lossless (decoded back exactly) and lossy, demux saw one frame")
        r.ok("pkg verify", [f"{len(LIBS)} checked, 0 damaged."])
        r.ok("echo tampered >> /usr/include/zlib.h")
        r.ok("pkg verify", ["zlib 1.4: 1 files changed or missing"], status=1)
        r.ok("pkg install zlib", [f"Installed zlib {versions['zlib']}."], seconds=120)
        r.ok("pkg verify", [f"{len(LIBS)} checked, 0 damaged."])
        results.append("pkg verify caught a changed header and pkg install put it back")
        r.ok("echo junk > /Packages/libwebp.pkg")
        r.ok("pkg verify", ["libwebp " + versions["libwebp"] + ": DAMAGED or missing"], status=1)
        r.ok("pkg install libwebp", [f"Installed libwebp {versions['libwebp']}."], seconds=120)
        r.ok("pkg verify", [f"{len(LIBS)} checked, 0 damaged."])
        results.append("pkg install repaired a package whose kept copy was damaged")
        publish(work, root, key, [(n, versions[n], os.path.join(pkgs, f"{n}.pkg")) for n in LIBS if n != "libffi"] + [("libffi", versions["libffi"] + ".1", ffi_next), ("loopa", "1.0", loop_a), ("loopb", "1.0", loop_b)], 200)
        r.ok("pkg upgrade", [f"Installed libffi {versions['libffi']}.1."], seconds=120)
        r.ok("ls /usr/share/licenses/libffi", ["LICENSE.txt"])
        got, text = r.step("ls /usr/share/licenses/libffi/LICENSE")
        if got == 0:
            g.fail("the upgrade left a file the new version no longer has")
        results.append("pkg upgrade replaced libffi and removed the file the new version dropped")
        r.ok("pkg install loopb", ["loopb needs loopa.", "Installed loopa 1.0.", "Installed loopb 1.0."])
        publish(work, root, key, [(n, versions[n], os.path.join(pkgs, f"{n}.pkg")) for n in LIBS if n != "libffi"] + [("libffi", versions["libffi"] + ".1", ffi_next), ("loopa", "1.1", loop_a2), ("loopb", "1.1", loop_b2)], 300)
        r.ok("pkg update", ["(serial 300)"])
        r.ok("pkg install loopb", ["Installed loopb 1.1."])
        r.ok("cat /usr/share/loopb/b/c", ["c"])
        r.ok("pkg install loopa", ["loopb already needs loopa"], status=1)
        r.ok("cat /usr/share/loopa/a", ["a"])
        r.ok("pkg remove loopb loopa", ["Removed loopb.", "Removed loopa."])
        results.append("pkg upgrade turned a file into a folder, and refused an upgrade that would make two packages need each other")
        r.ok("pkg remove zlib", ["zlib is needed by freetype, libpng"], status=1)
        r.ok("pkg remove expat", ["expat is needed by fontconfig"], status=1)
        r.ok("pkg remove harfbuzz fontconfig freetype libpng zlib expat libffi libjpeg-turbo libwebp", [f"Removed {n}." for n in LIBS], seconds=120)
        r.ok("pkg installed", ["No packages are installed."])
        r.ok("find /usr | sort > /root/after.txt; cmp /root/before.txt /root/after.txt", why="/usr is not back to what it was before the installs")
        r.ok("ls /usr/include/stdio.h /usr/lib/libc.a")
        r.ok("cd /root && gcc -O2 -o t_again t_expat.c -lexpat", status=1)
        results.append(f"pkg remove refused to take away a dependency, then removed all {len(LIBS)} and every one of their {len(every)} files; /usr is as it was and the system headers are untouched")
        g.finish()
    finally:
        g.close()
        httpd.shutdown()
    print("\nPASS:\n- " + "\n- ".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
