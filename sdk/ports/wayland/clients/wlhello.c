#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/input-event-codes.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include <wayland-client.h>
#include <xkbcommon/xkbcommon.h>

#include "xdg-decoration-unstable-v1-client-protocol.h"
#include "xdg-shell-client-protocol.h"

#define BG 0xFF2A9D8Fu
#define BAR 0xFFF4F1DEu
#define MARK 0xFFE76F51u
#define COPIED "wayland says hi"
#define TEXT_MAX 256

struct app {
    struct wl_display *display;
    struct wl_compositor *compositor;
    struct wl_shm *shm;
    struct xdg_wm_base *wm;
    struct wl_seat *seat;
    struct wl_data_device_manager *data_manager;
    struct wl_data_device *data_device;
    struct zxdg_decoration_manager_v1 *decorations;
    struct wl_surface *surface;
    struct xdg_surface *xdg;
    struct xdg_toplevel *toplevel;
    struct wl_keyboard *keyboard;
    struct wl_pointer *pointer;
    struct wl_data_offer *selection;
    struct xkb_context *xkb;
    struct xkb_keymap *keymap;
    struct xkb_state *state;
    int width, height;
    int configured;
    int running;
    int mark_x, mark_y;
    double px, py;
    char typed[TEXT_MAX];
    size_t typed_len;
    uint32_t serial;
};

static int buffer_fd(size_t size) {
    int fd = memfd_create("wlhello", MFD_CLOEXEC);
    if (fd < 0)
        return -1;
    if (ftruncate(fd, (off_t)size) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static void buffer_release(void *data, struct wl_buffer *buffer) {
    (void)data;
    wl_buffer_destroy(buffer);
}

static const struct wl_buffer_listener buffer_listener = {buffer_release};

static void draw(struct app *a) {
    int w = a->width, h = a->height, stride = w * 4, x, y;
    size_t size = (size_t)stride * h;
    int fd = buffer_fd(size);
    uint32_t *px;
    struct wl_shm_pool *pool;
    struct wl_buffer *buffer;

    if (fd < 0) {
        printf("wlhello: cannot make a %dx%d buffer (%s)\n", w, h, strerror(errno));
        fflush(stdout);
        return;
    }
    px = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (px == MAP_FAILED) {
        printf("wlhello: cannot map a %dx%d buffer (%s)\n", w, h, strerror(errno));
        fflush(stdout);
        close(fd);
        return;
    }
    for (y = 0; y < h; y++)
        for (x = 0; x < w; x++)
            px[y * w + x] = BG;
    for (y = 8; y < 24 && y < h; y++)
        for (x = 8; x < 8 + (int)a->typed_len * 12 && x < w; x++)
            px[y * w + x] = BAR;
    for (y = a->mark_y - 6; y < a->mark_y + 6; y++)
        for (x = a->mark_x - 6; x < a->mark_x + 6; x++)
            if (x >= 0 && y >= 0 && x < w && y < h)
                px[y * w + x] = MARK;
    munmap(px, size);
    pool = wl_shm_create_pool(a->shm, fd, (int32_t)size);
    buffer = wl_shm_pool_create_buffer(pool, 0, w, h, stride, WL_SHM_FORMAT_XRGB8888);
    wl_shm_pool_destroy(pool);
    close(fd);
    wl_buffer_add_listener(buffer, &buffer_listener, NULL);
    wl_surface_attach(a->surface, buffer, 0, 0);
    wl_surface_damage_buffer(a->surface, 0, 0, w, h);
    wl_surface_commit(a->surface);
}

static void wm_ping(void *data, struct xdg_wm_base *wm, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(wm, serial);
}

static const struct xdg_wm_base_listener wm_listener = {wm_ping};

static void xdg_configure(void *data, struct xdg_surface *xdg, uint32_t serial) {
    struct app *a = data;
    xdg_surface_ack_configure(xdg, serial);
    a->configured = 1;
    draw(a);
}

static const struct xdg_surface_listener xdg_listener = {xdg_configure};

static void top_configure(void *data, struct xdg_toplevel *top, int32_t w, int32_t h, struct wl_array *states) {
    struct app *a = data;
    (void)top;
    (void)states;
    if (w > 0 && h > 0 && (w != a->width || h != a->height)) {
        a->width = w;
        a->height = h;
        printf("wlhello: configure %dx%d\n", w, h);
        fflush(stdout);
    }
}

static void top_close(void *data, struct xdg_toplevel *top) {
    static int asked;
    struct app *a = data;
    (void)top;
    if (!asked++) {
        printf("wlhello: asking before closing\n");
        fflush(stdout);
        return;
    }
    printf("wlhello: closing\n");
    fflush(stdout);
    a->running = 0;
}

static void top_bounds(void *data, struct xdg_toplevel *top, int32_t w, int32_t h) {
    (void)data;
    (void)top;
    (void)w;
    (void)h;
}

static void top_caps(void *data, struct xdg_toplevel *top, struct wl_array *caps) {
    (void)data;
    (void)top;
    (void)caps;
}

static const struct xdg_toplevel_listener top_listener = {top_configure, top_close, top_bounds, top_caps};

static void deco_configure(void *data, struct zxdg_toplevel_decoration_v1 *deco, uint32_t mode) {
    (void)data;
    (void)deco;
    printf("wlhello: decoration %s\n", mode == ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE ? "server side" : "client side");
    fflush(stdout);
}

static const struct zxdg_toplevel_decoration_v1_listener deco_listener = {deco_configure};

static void source_target(void *data, struct wl_data_source *s, const char *mime) {
    (void)data;
    (void)s;
    (void)mime;
}

static void source_send(void *data, struct wl_data_source *s, const char *mime, int32_t fd) {
    (void)data;
    (void)s;
    (void)mime;
    if (write(fd, COPIED, strlen(COPIED)) < 0)
        perror("wlhello: write");
    close(fd);
    printf("wlhello: sent the selection\n");
    fflush(stdout);
}

static void source_cancelled(void *data, struct wl_data_source *s) {
    (void)data;
    wl_data_source_destroy(s);
}

static const struct wl_data_source_listener source_listener = {source_target, source_send, source_cancelled, NULL, NULL, NULL};

static void offer_offer(void *data, struct wl_data_offer *offer, const char *mime) {
    (void)data;
    if (!strcmp(mime, "text/plain;charset=utf-8"))
        wl_data_offer_set_user_data(offer, (void *)1);
}

static const struct wl_data_offer_listener offer_listener = {offer_offer, NULL, NULL};

static void device_data_offer(void *data, struct wl_data_device *dev, struct wl_data_offer *offer) {
    (void)data;
    (void)dev;
    wl_data_offer_add_listener(offer, &offer_listener, NULL);
}

static void device_selection(void *data, struct wl_data_device *dev, struct wl_data_offer *offer) {
    struct app *a = data;
    (void)dev;
    if (a->selection)
        wl_data_offer_destroy(a->selection);
    a->selection = offer;
}

static void device_enter(void *data, struct wl_data_device *d, uint32_t serial, struct wl_surface *s, wl_fixed_t x, wl_fixed_t y, struct wl_data_offer *o) {
    (void)data, (void)d, (void)serial, (void)s, (void)x, (void)y, (void)o;
}

static void device_leave(void *data, struct wl_data_device *d) {
    (void)data, (void)d;
}

static void device_motion(void *data, struct wl_data_device *d, uint32_t t, wl_fixed_t x, wl_fixed_t y) {
    (void)data, (void)d, (void)t, (void)x, (void)y;
}

static void device_drop(void *data, struct wl_data_device *d) {
    (void)data, (void)d;
}

static const struct wl_data_device_listener device_listener = {device_data_offer, device_enter, device_leave, device_motion, device_drop, device_selection};

static void copy(struct app *a) {
    struct wl_data_source *s = wl_data_device_manager_create_data_source(a->data_manager);
    wl_data_source_add_listener(s, &source_listener, a);
    wl_data_source_offer(s, "text/plain;charset=utf-8");
    wl_data_source_offer(s, "UTF8_STRING");
    wl_data_device_set_selection(a->data_device, s, a->serial);
    printf("wlhello: copied\n");
    fflush(stdout);
}

static void paste(struct app *a) {
    int fds[2];
    char buf[512];
    size_t got = 0;
    ssize_t n;

    if (!a->selection || !wl_data_offer_get_user_data(a->selection)) {
        printf("wlhello: nothing to paste\n");
        fflush(stdout);
        return;
    }
    if (pipe2(fds, O_CLOEXEC) < 0)
        return;
    wl_data_offer_receive(a->selection, "text/plain;charset=utf-8", fds[1]);
    close(fds[1]);
    wl_display_flush(a->display);
    while (got < sizeof(buf) - 1) {
        struct pollfd p = {fds[0], POLLIN, 0};
        if (poll(&p, 1, 3000) <= 0)
            break;
        n = read(fds[0], buf + got, sizeof(buf) - 1 - got);
        if (n <= 0)
            break;
        got += (size_t)n;
    }
    close(fds[0]);
    buf[got] = 0;
    printf("wlhello: pasted '%s'\n", buf);
    fflush(stdout);
}

static void kb_keymap(void *data, struct wl_keyboard *kb, uint32_t format, int32_t fd, uint32_t size) {
    struct app *a = data;
    char *text;
    (void)kb;
    if (format != WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1) {
        close(fd);
        return;
    }
    text = mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
    close(fd);
    if (text == MAP_FAILED)
        return;
    if (a->state)
        xkb_state_unref(a->state);
    if (a->keymap)
        xkb_keymap_unref(a->keymap);
    a->keymap = xkb_keymap_new_from_string(a->xkb, text, XKB_KEYMAP_FORMAT_TEXT_V1, XKB_KEYMAP_COMPILE_NO_FLAGS);
    munmap(text, size);
    a->state = a->keymap ? xkb_state_new(a->keymap) : NULL;
    printf("wlhello: keymap %s\n", a->state ? "ok" : "failed");
    fflush(stdout);
}

static void kb_enter(void *data, struct wl_keyboard *kb, uint32_t serial, struct wl_surface *s, struct wl_array *keys) {
    (void)data, (void)kb, (void)serial, (void)s, (void)keys;
    printf("wlhello: keyboard focus\n");
    fflush(stdout);
}

static void kb_leave(void *data, struct wl_keyboard *kb, uint32_t serial, struct wl_surface *s) {
    (void)data, (void)kb, (void)serial, (void)s;
}

static void kb_key(void *data, struct wl_keyboard *kb, uint32_t serial, uint32_t time, uint32_t key, uint32_t pressed) {
    struct app *a = data;
    char text[16], name[64];
    xkb_keysym_t sym;
    int ctrl, super;
    (void)kb;
    (void)time;
    a->serial = serial;
    if (!pressed || !a->state)
        return;
    sym = xkb_state_key_get_one_sym(a->state, key + 8);
    xkb_keysym_get_name(sym, name, sizeof(name));
    xkb_state_key_get_utf8(a->state, key + 8, text, sizeof(text));
    ctrl = xkb_state_mod_name_is_active(a->state, XKB_MOD_NAME_CTRL, XKB_STATE_MODS_EFFECTIVE) > 0;
    super = xkb_state_mod_name_is_active(a->state, XKB_MOD_NAME_LOGO, XKB_STATE_MODS_EFFECTIVE) > 0;
    printf("wlhello: key %u %s%s%s\n", key, ctrl ? "ctrl+" : "", super ? "super+" : "", name);
    if ((ctrl || super) && (sym == XKB_KEY_c || sym == XKB_KEY_C)) {
        copy(a);
    } else if ((ctrl || super) && (sym == XKB_KEY_v || sym == XKB_KEY_V)) {
        paste(a);
    } else if (sym == XKB_KEY_Return) {
        printf("wlhello: typed %.*s\n", (int)a->typed_len, a->typed);
        a->typed_len = 0;
    } else if (sym == XKB_KEY_BackSpace) {
        if (a->typed_len)
            a->typed_len--;
    } else if (!ctrl && !super && text[0] >= ' ' && a->typed_len + strlen(text) < TEXT_MAX) {
        memcpy(a->typed + a->typed_len, text, strlen(text));
        a->typed_len += strlen(text);
    }
    fflush(stdout);
    if (a->configured)
        draw(a);
}

static void kb_modifiers(void *data, struct wl_keyboard *kb, uint32_t serial, uint32_t dep, uint32_t lat, uint32_t lock, uint32_t group) {
    struct app *a = data;
    (void)kb;
    (void)serial;
    if (a->state)
        xkb_state_update_mask(a->state, dep, lat, lock, 0, 0, group);
}

static void kb_repeat(void *data, struct wl_keyboard *kb, int32_t rate, int32_t delay) {
    (void)data, (void)kb, (void)rate, (void)delay;
}

static const struct wl_keyboard_listener kb_listener = {kb_keymap, kb_enter, kb_leave, kb_key, kb_modifiers, kb_repeat};

static void ptr_enter(void *data, struct wl_pointer *p, uint32_t serial, struct wl_surface *s, wl_fixed_t x, wl_fixed_t y) {
    struct app *a = data;
    (void)p, (void)serial, (void)s;
    a->px = wl_fixed_to_double(x);
    a->py = wl_fixed_to_double(y);
}

static void ptr_leave(void *data, struct wl_pointer *p, uint32_t serial, struct wl_surface *s) {
    (void)data, (void)p, (void)serial, (void)s;
}

static void ptr_motion(void *data, struct wl_pointer *p, uint32_t time, wl_fixed_t x, wl_fixed_t y) {
    struct app *a = data;
    (void)p, (void)time;
    a->px = wl_fixed_to_double(x);
    a->py = wl_fixed_to_double(y);
}

static void ptr_button(void *data, struct wl_pointer *p, uint32_t serial, uint32_t time, uint32_t button, uint32_t state) {
    struct app *a = data;
    (void)p, (void)time;
    a->serial = serial;
    printf("wlhello: button %u %s at %d %d\n", button, state ? "pressed" : "released", (int)a->px, (int)a->py);
    fflush(stdout);
    if (state && button == BTN_LEFT) {
        a->mark_x = (int)a->px;
        a->mark_y = (int)a->py;
        if (a->configured)
            draw(a);
    }
}

static void ptr_axis(void *data, struct wl_pointer *p, uint32_t time, uint32_t axis, wl_fixed_t value) {
    (void)data, (void)p, (void)time;
    printf("wlhello: scroll %u %.1f\n", axis, wl_fixed_to_double(value));
    fflush(stdout);
}

static void ptr_frame(void *data, struct wl_pointer *p) {
    (void)data, (void)p;
}

static void ptr_source(void *data, struct wl_pointer *p, uint32_t s) {
    (void)data, (void)p, (void)s;
}

static void ptr_stop(void *data, struct wl_pointer *p, uint32_t t, uint32_t axis) {
    (void)data, (void)p, (void)t, (void)axis;
}

static void ptr_discrete(void *data, struct wl_pointer *p, uint32_t axis, int32_t d) {
    (void)data, (void)p, (void)axis, (void)d;
}

static const struct wl_pointer_listener ptr_listener = {ptr_enter, ptr_leave, ptr_motion, ptr_button, ptr_axis, ptr_frame, ptr_source, ptr_stop, ptr_discrete};

static void seat_caps(void *data, struct wl_seat *seat, uint32_t caps) {
    struct app *a = data;
    if ((caps & WL_SEAT_CAPABILITY_KEYBOARD) && !a->keyboard) {
        a->keyboard = wl_seat_get_keyboard(seat);
        wl_keyboard_add_listener(a->keyboard, &kb_listener, a);
    }
    if ((caps & WL_SEAT_CAPABILITY_POINTER) && !a->pointer) {
        a->pointer = wl_seat_get_pointer(seat);
        wl_pointer_add_listener(a->pointer, &ptr_listener, a);
    }
}

static void seat_name(void *data, struct wl_seat *seat, const char *name) {
    (void)data, (void)seat, (void)name;
}

static const struct wl_seat_listener seat_listener = {seat_caps, seat_name};

static void global(void *data, struct wl_registry *reg, uint32_t name, const char *iface, uint32_t version) {
    struct app *a = data;
    if (!strcmp(iface, wl_compositor_interface.name))
        a->compositor = wl_registry_bind(reg, name, &wl_compositor_interface, 4);
    else if (!strcmp(iface, wl_shm_interface.name))
        a->shm = wl_registry_bind(reg, name, &wl_shm_interface, 1);
    else if (!strcmp(iface, xdg_wm_base_interface.name))
        a->wm = wl_registry_bind(reg, name, &xdg_wm_base_interface, 1);
    else if (!strcmp(iface, wl_seat_interface.name))
        a->seat = wl_registry_bind(reg, name, &wl_seat_interface, version < 5 ? version : 5);
    else if (!strcmp(iface, wl_data_device_manager_interface.name))
        a->data_manager = wl_registry_bind(reg, name, &wl_data_device_manager_interface, 3);
    else if (!strcmp(iface, zxdg_decoration_manager_v1_interface.name))
        a->decorations = wl_registry_bind(reg, name, &zxdg_decoration_manager_v1_interface, 1);
}

static void global_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data, (void)reg, (void)name;
}

static const struct wl_registry_listener registry_listener = {global, global_remove};

int main(void) {
    struct app a;
    struct wl_registry *reg;

    memset(&a, 0, sizeof(a));
    a.width = 360;
    a.height = 240;
    a.mark_x = -100;
    a.running = 1;
    a.display = wl_display_connect(NULL);
    if (!a.display) {
        fprintf(stderr, "wlhello: cannot connect to the Wayland display (%s)\n", strerror(errno));
        return 1;
    }
    a.xkb = xkb_context_new(XKB_CONTEXT_NO_ENVIRONMENT_NAMES | XKB_CONTEXT_NO_DEFAULT_INCLUDES);
    reg = wl_display_get_registry(a.display);
    wl_registry_add_listener(reg, &registry_listener, &a);
    wl_display_roundtrip(a.display);
    if (!a.compositor || !a.shm || !a.wm) {
        fprintf(stderr, "wlhello: the compositor lacks wl_compositor, wl_shm or xdg_wm_base\n");
        return 1;
    }
    xdg_wm_base_add_listener(a.wm, &wm_listener, &a);
    if (a.seat)
        wl_seat_add_listener(a.seat, &seat_listener, &a);
    if (a.data_manager && a.seat) {
        a.data_device = wl_data_device_manager_get_data_device(a.data_manager, a.seat);
        wl_data_device_add_listener(a.data_device, &device_listener, &a);
    }
    a.surface = wl_compositor_create_surface(a.compositor);
    a.xdg = xdg_wm_base_get_xdg_surface(a.wm, a.surface);
    xdg_surface_add_listener(a.xdg, &xdg_listener, &a);
    a.toplevel = xdg_surface_get_toplevel(a.xdg);
    xdg_toplevel_add_listener(a.toplevel, &top_listener, &a);
    xdg_toplevel_set_title(a.toplevel, "Wayland hello");
    xdg_toplevel_set_app_id(a.toplevel, "wlhello");
    if (a.decorations) {
        struct zxdg_toplevel_decoration_v1 *d = zxdg_decoration_manager_v1_get_toplevel_decoration(a.decorations, a.toplevel);
        zxdg_toplevel_decoration_v1_add_listener(d, &deco_listener, &a);
        zxdg_toplevel_decoration_v1_set_mode(d, ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE);
    }
    wl_surface_commit(a.surface);
    printf("wlhello: connected to %s/%s\n", getenv("XDG_RUNTIME_DIR") ? getenv("XDG_RUNTIME_DIR") : "?", getenv("WAYLAND_DISPLAY") ? getenv("WAYLAND_DISPLAY") : "wayland-0");
    fflush(stdout);
    while (a.running && wl_display_dispatch(a.display) != -1) {
    }
    if (a.running) {
        fprintf(stderr, "wlhello: lost the connection to the compositor\n");
        return 1;
    }
    xdg_toplevel_destroy(a.toplevel);
    xdg_surface_destroy(a.xdg);
    wl_surface_destroy(a.surface);
    wl_display_roundtrip(a.display);
    wl_display_disconnect(a.display);
    printf("wlhello: bye\n");
    return 0;
}
