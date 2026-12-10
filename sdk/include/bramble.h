#ifndef BRAMBLE_H
#define BRAMBLE_H

#include <stdint.h>
#include <string.h>

#define BW_RESIZE 1
#define BW_CLOSE 2
#define BW_MOVE 3
#define BW_DOWN 4
#define BW_UP 5
#define BW_WHEEL 6
#define BW_KEY 7
#define BW_FOCUS 8
#define BW_OPEN 9

#define BW_KEY_CHAR 0
#define BW_KEY_ENTER 1
#define BW_KEY_BACK 2
#define BW_KEY_TAB 3
#define BW_KEY_ESC 4
#define BW_KEY_LEFT 5
#define BW_KEY_RIGHT 6
#define BW_KEY_UP 7
#define BW_KEY_DOWN 8
#define BW_KEY_HOME 9
#define BW_KEY_END 10
#define BW_KEY_PAGEUP 11
#define BW_KEY_PAGEDOWN 12
#define BW_KEY_DELETE 13

struct bw_event {
    uint32_t kind, window;
    int32_t x, y;
    uint32_t a, b, c;
    int32_t d;
};

static inline long bramble_syscall6(long n, long a0, long a1, long a2, long a3, long a4, long a5) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x3 __asm__("x3") = a3;
    register long x4 __asm__("x4") = a4;
    register long x5 __asm__("x5") = a5;
    register long x8 __asm__("x8") = n;
    __asm__ __volatile__(
        "svc #0"
        : "+r"(x0)
        : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x8)
        : "memory", "cc");
    return x0;
}

static inline int bw_open(const char *title, int w, int h) {
    long r = bramble_syscall6(1025, (long)title, (long)strlen(title), w < 1 ? 1 : w, h < 1 ? 1 : h, 1, 0);
    return (int)r;
}

static inline int bw_present(int id, const uint32_t *px, int w, int h) {
    return (int)bramble_syscall6(1026, (long)id, (long)px, w, h, w, 0);
}

#define BW_SURFACE_BUFFERS 2

struct bw_surface {
    int window;
    int width, height, stride;
    uint32_t *base;
    unsigned long size;
    int back;
};

static inline uint32_t *bw_surface_pixels(const struct bw_surface *s) {
    return (uint32_t *)((char *)s->base + s->size * (unsigned long)s->back);
}

static inline void bw_surface_close(struct bw_surface *s) {
    if (s->base)
        bramble_syscall6(215, (long)s->base, (long)(s->size * BW_SURFACE_BUFFERS), 0, 0, 0, 0);
    memset(s, 0, sizeof *s);
}

static inline int bw_surface_open(struct bw_surface *s, int window, int w, int h, int stride) {
    long at;
    if (stride < w)
        stride = w;
    at = bramble_syscall6(1047, window, w, h, stride, 0, 0);
    if (at < 0 && at > -4096)
        return (int)at;
    bw_surface_close(s);
    s->window = window;
    s->width = w;
    s->height = h;
    s->stride = stride;
    s->base = (uint32_t *)at;
    s->size = ((unsigned long)stride * (unsigned long)h * 4 + 4095) & ~4095UL;
    s->back = 0;
    return 0;
}

static inline int bw_surface_present(struct bw_surface *s, int x, int y, int w, int h) {
    uint32_t r[4] = {(uint32_t)x, (uint32_t)y, (uint32_t)w, (uint32_t)h};
    long next;
    if (!s->base)
        return -22;
    next = bramble_syscall6(1048, s->window, s->back, s->width, s->height, w > 0 && h > 0 ? (long)r : 0, 0);
    if (next < 0)
        return (int)next;
    s->back = (int)next;
    return 0;
}

static inline int bw_next(struct bw_event *e, long timeout_ms) {
    long r = bramble_syscall6(1027, (long)e, timeout_ms, 0, 0, 0, 0);
    return r > 0 ? 1 : 0;
}

static inline int bw_title(int id, const char *title) {
    return (int)bramble_syscall6(1029, (long)id, (long)title, (long)strlen(title), 0, 0, 0);
}

static inline void bw_close(int id) {
    bramble_syscall6(1028, (long)id, 0, 0, 0, 0, 0);
}

static inline int bw_clip_set(const char *text) {
    return (int)bramble_syscall6(1030, (long)text, (long)strlen(text), 0, 0, 0, 0);
}

static inline int bw_clip_get(char *buf, int len) {
    if (len < 1)
        return 0;
    long got = bramble_syscall6(1031, (long)buf, len - 1, 0, 0, 0, 0);
    if (got < 0)
        got = 0;
    if (got > len - 1)
        got = len - 1;
    buf[got] = 0;
    return (int)got;
}

static inline int bw_opened(char *buf, int len) {
    if (len < 1)
        return -22;
    long n = bramble_syscall6(1032, (long)buf, len - 1, 0, 0, 0, 0);
    if (n < 0)
        return (int)n;
    buf[n] = 0;
    return (int)n;
}

#endif
