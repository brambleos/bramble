#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <dav1d/dav1d.h>

static uint64_t fnv = 0xcbf29ce484222325ULL;
static int frames;

static void hash(const uint8_t *p, size_t n) {
    for (size_t i = 0; i < n; i++) {
        fnv ^= p[i];
        fnv *= 0x100000001b3ULL;
    }
}

static void picture(Dav1dPicture *pic) {
    int w = pic->p.w, h = pic->p.h, cw = (w + 1) / 2, ch = (h + 1) / 2;
    for (int y = 0; y < h; y++) hash((const uint8_t *)pic->data[0] + y * pic->stride[0], w);
    for (int p = 1; p < 3; p++)
        for (int y = 0; y < ch; y++) hash((const uint8_t *)pic->data[p] + y * pic->stride[1], cw);
    frames++;
}

static int drain(Dav1dContext *c, int *w, int *h) {
    for (;;) {
        Dav1dPicture pic = {0};
        int r = dav1d_get_picture(c, &pic);
        if (r == DAV1D_ERR(EAGAIN)) return 0;
        if (r < 0) return r;
        if (pic.p.layout != DAV1D_PIXEL_LAYOUT_I420 || pic.p.bpc != 8) return -1;
        *w = pic.p.w;
        *h = pic.p.h;
        picture(&pic);
        dav1d_picture_unref(&pic);
    }
}

int main(int argc, char **argv) {
    FILE *f = fopen(argc > 1 ? argv[1] : "/usr/share/media-test/clip.ivf", "rb");
    uint8_t head[32];
    if (!f || fread(head, 1, 32, f) != 32 || memcmp(head, "DKIF", 4) || memcmp(head + 8, "AV01", 4)) {
        printf("not an AV1 IVF file\n");
        return 1;
    }
    Dav1dSettings s;
    dav1d_default_settings(&s);
    s.n_threads = 2;
    Dav1dContext *c;
    if (dav1d_open(&c, &s) < 0) return 1;
    int w = 0, h = 0, packets = 0;
    uint8_t fh[12];
    while (fread(fh, 1, 12, f) == 12) {
        uint32_t size = fh[0] | fh[1] << 8 | fh[2] << 16 | (uint32_t)fh[3] << 24;
        Dav1dData data;
        uint8_t *p = dav1d_data_create(&data, size);
        if (!p || fread(p, 1, size, f) != size) return 1;
        packets++;
        while (data.sz > 0) {
            int r = dav1d_send_data(c, &data);
            if (r < 0 && r != DAV1D_ERR(EAGAIN)) {
                printf("dav1d_send_data failed %d\n", r);
                return 1;
            }
            if (drain(c, &w, &h) < 0) return 1;
        }
    }
    for (int i = 0; i < 64; i++) {
        int before = frames;
        if (drain(c, &w, &h) < 0) return 1;
        if (frames == before && i > 2) break;
    }
    dav1d_close(&c);
    printf("dav1d %s packets %d frames %d %dx%d fnv %016llx\n", dav1d_version(), packets, frames, w, h, (unsigned long long)fnv);
    return frames > 0 ? 0 : 1;
}
