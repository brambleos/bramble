#include <stdlib.h>

#include "../include/bramble.h"

#define BG 0xFF24344Du
#define SQ 0xFFFFFFFFu

static void fill(uint32_t *px, int w, int h) {
    int i;
    for (i = 0; i < w * h; i++)
        px[i] = BG;
}

static void square(uint32_t *px, int w, int h, int cx, int cy) {
    int x, y;
    for (y = cy - 20; y < cy + 20; y++) {
        if (y < 0 || y >= h)
            continue;
        for (x = cx - 20; x < cx + 20; x++) {
            if (x < 0 || x >= w)
                continue;
            px[y * w + x] = SQ;
        }
    }
}

int main(void) {
    int id, w, h, mx, my;
    uint32_t *px;
    struct bw_event e;

    id = bw_open("C Window", 320, 200);
    if (id < 0)
        return 1;
    w = 320;
    h = 200;
    px = malloc((size_t)w * h * sizeof(uint32_t));
    if (!px) {
        bw_close(id);
        return 1;
    }
    mx = w / 2;
    my = h / 2;
    fill(px, w, h);
    square(px, w, h, mx, my);
    bw_present(id, px, w, h);

    for (;;) {
        if (bw_next(&e, 1000) != 1)
            continue;
        switch (e.kind) {
        case BW_RESIZE:
            free(px);
            w = (int)e.a;
            h = (int)e.b;
            if (w < 1)
                w = 1;
            if (h < 1)
                h = 1;
            px = malloc((size_t)w * h * sizeof(uint32_t));
            if (!px)
                return 1;
            break;
        case BW_MOVE:
            mx = e.x;
            my = e.y;
            break;
        case BW_KEY:
            if (e.a == BW_KEY_ESC)
                goto done;
            break;
        case BW_CLOSE:
            goto done;
        }
        fill(px, w, h);
        square(px, w, h, mx, my);
        bw_present(id, px, w, h);
    }

done:
    bw_close(id);
    free(px);
    return 0;
}
