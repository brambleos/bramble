#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ass/ass.h>

#define W 320
#define H 240

static const char script[] =
    "[Script Info]\nScriptType: v4.00+\nPlayResX: 320\nPlayResY: 240\nWrapStyle: 0\n\n"
    "[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, "
    "Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n"
    "Style: Default,Inter Variable,28,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,20,1\n\n"
    "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    "Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,Hello from Bramble\n";

static unsigned char canvas[H][W];
static char font_used[512];

static void messages(int level, const char *fmt, va_list args, void *data) {
    (void)data;
    char line[512];
    vsnprintf(line, sizeof line, fmt, args);
    if (strstr(line, "fontselect: (") && !font_used[0]) snprintf(font_used, sizeof font_used, "%s", line);
    if (level <= 1) fprintf(stderr, "libass: %s\n", line);
}

int main(int argc, char **argv) {
    int embedded = argc > 1 && !strcmp(argv[1], "embedded");
    ASS_Library *lib = ass_library_init();
    ass_set_message_cb(lib, messages, NULL);
    ASS_Renderer *r = ass_renderer_init(lib);
    if (!lib || !r) return 1;
    ass_set_frame_size(r, W, H);
    if (embedded) {
        FILE *f = fopen("/System/Library/Fonts/UI-Regular.ttf", "rb");
        if (!f) {
            printf("no UI-Regular.ttf\n");
            return 1;
        }
        static char data[4 << 20];
        size_t n = fread(data, 1, sizeof data, f);
        fclose(f);
        ass_add_font(lib, "UI-Regular.ttf", data, (int)n);
        ass_set_fonts(r, NULL, "Inter Variable", ASS_FONTPROVIDER_NONE, NULL, 0);
    } else {
        ass_set_fonts(r, NULL, "sans-serif", ASS_FONTPROVIDER_FONTCONFIG, NULL, 1);
    }
    ASS_Track *t = ass_read_memory(lib, (char *)script, sizeof script - 1, NULL);
    if (!t || t->n_events != 1) {
        printf("script not parsed\n");
        return 1;
    }
    int change, images = 0;
    long covered = 0;
    int x0 = W, y0 = H, x1 = -1, y1 = -1;
    for (ASS_Image *img = ass_render_frame(r, t, 1000, &change); img; img = img->next) {
        images++;
        unsigned alpha = 255 - (img->color & 0xff);
        for (int y = 0; y < img->h; y++)
            for (int x = 0; x < img->w; x++) {
                int cx = img->dst_x + x, cy = img->dst_y + y;
                if (cx < 0 || cy < 0 || cx >= W || cy >= H) continue;
                unsigned v = img->bitmap[y * img->stride + x] * alpha / 255;
                if (v > canvas[cy][cx]) canvas[cy][cx] = (unsigned char)v;
            }
    }
    for (int y = 0; y < H; y++)
        for (int x = 0; x < W; x++)
            if (canvas[y][x] > 128) {
                covered++;
                if (x < x0) x0 = x;
                if (y < y0) y0 = y;
                if (x > x1) x1 = x;
                if (y > y1) y1 = y;
            }
    printf("libass %x %s images %d covered %ld box %d,%d-%d,%d\n", ass_library_version(), embedded ? "embedded" : "fontconfig", images, covered, x0, y0, x1, y1);
    if (font_used[0]) printf("%s\n", font_used);
    for (int y = y0; y <= y1 && y >= 0; y += 3) {
        for (int x = x0; x <= x1; x += 2) putchar(canvas[y][x] > 128 ? '#' : ' ');
        putchar('\n');
    }
    ass_free_track(t);
    ass_renderer_done(r);
    ass_library_done(lib);
    return images > 0 && covered > 300 && y0 > H / 2 && x1 - x0 > 100 ? 0 : 1;
}
