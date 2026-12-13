#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include <wayland-client.h>

#include "xdg-shell-client-protocol.h"

#define FILL 0xFFE67814u

struct app {
    struct wl_compositor *compositor;
    struct wl_shm *shm;
    struct xdg_wm_base *wm;
    struct wl_seat *seat;
    struct wl_pointer *pointer;
    struct wl_surface *surface;
    int width, height;
    int running;
    double px, py;
};

static void buffer_release(void *data, struct wl_buffer *buffer) {
    (void)data;
    wl_buffer_destroy(buffer);
}

static const struct wl_buffer_listener buffer_listener = {buffer_release};

static void draw(struct app *a) {
    int w = a->width, h = a->height, stride = w * 4, i;
    size_t size = (size_t)stride * h;
    int fd = memfd_create("wlkiosk", MFD_CLOEXEC);
    uint32_t *px;
    struct wl_shm_pool *pool;
    struct wl_buffer *buffer;

    if (fd < 0 || ftruncate(fd, (off_t)size) < 0) {
        printf("wlkiosk: cannot make a %dx%d buffer (%s)\n", w, h, strerror(errno));
        fflush(stdout);
        if (fd >= 0)
            close(fd);
        return;
    }
    px = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (px == MAP_FAILED) {
        printf("wlkiosk: cannot map a %dx%d buffer (%s)\n", w, h, strerror(errno));
        fflush(stdout);
        close(fd);
        return;
    }
    for (i = 0; i < w * h; i++)
        px[i] = FILL;
    munmap(px, size);
    pool = wl_shm_create_pool(a->shm, fd, (int32_t)size);
    buffer = wl_shm_pool_create_buffer(pool, 0, w, h, stride, WL_SHM_FORMAT_XRGB8888);
    wl_shm_pool_destroy(pool);
    close(fd);
    wl_buffer_add_listener(buffer, &buffer_listener, NULL);
    wl_surface_attach(a->surface, buffer, 0, 0);
    wl_surface_damage_buffer(a->surface, 0, 0, w, h);
    wl_surface_commit(a->surface);
    printf("wlkiosk: drew %dx%d\n", w, h);
    fflush(stdout);
}

static void wm_ping(void *data, struct xdg_wm_base *wm, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(wm, serial);
}

static const struct xdg_wm_base_listener wm_listener = {wm_ping};

static void xdg_configure(void *data, struct xdg_surface *xdg, uint32_t serial) {
    xdg_surface_ack_configure(xdg, serial);
    draw(data);
}

static const struct xdg_surface_listener xdg_listener = {xdg_configure};

static void top_configure(void *data, struct xdg_toplevel *top, int32_t w, int32_t h, struct wl_array *states) {
    struct app *a = data;
    (void)top;
    (void)states;
    if (w > 0 && h > 0) {
        a->width = w;
        a->height = h;
    }
}

static void top_close(void *data, struct xdg_toplevel *top) {
    struct app *a = data;
    (void)top;
    a->running = 0;
}

static const struct xdg_toplevel_listener top_listener = {.configure = top_configure, .close = top_close};

static void p_enter(void *data, struct wl_pointer *p, uint32_t serial, struct wl_surface *s, wl_fixed_t x, wl_fixed_t y) {
    struct app *a = data;
    (void)p;
    (void)serial;
    (void)s;
    a->px = wl_fixed_to_double(x);
    a->py = wl_fixed_to_double(y);
}

static void p_leave(void *data, struct wl_pointer *p, uint32_t serial, struct wl_surface *s) {
    (void)data;
    (void)p;
    (void)serial;
    (void)s;
}

static void p_motion(void *data, struct wl_pointer *p, uint32_t time, wl_fixed_t x, wl_fixed_t y) {
    struct app *a = data;
    (void)p;
    (void)time;
    a->px = wl_fixed_to_double(x);
    a->py = wl_fixed_to_double(y);
}

static void p_button(void *data, struct wl_pointer *p, uint32_t serial, uint32_t time, uint32_t button, uint32_t state) {
    struct app *a = data;
    (void)p;
    (void)serial;
    (void)time;
    if (state == WL_POINTER_BUTTON_STATE_PRESSED) {
        printf("wlkiosk: click %u at %d %d\n", button, (int)a->px, (int)a->py);
        fflush(stdout);
    }
}

static void p_axis(void *data, struct wl_pointer *p, uint32_t time, uint32_t axis, wl_fixed_t value) {
    (void)data;
    (void)p;
    (void)time;
    (void)axis;
    (void)value;
}

static const struct wl_pointer_listener pointer_listener = {.enter = p_enter, .leave = p_leave, .motion = p_motion, .button = p_button, .axis = p_axis};

static void seat_caps(void *data, struct wl_seat *seat, uint32_t caps) {
    struct app *a = data;
    if ((caps & WL_SEAT_CAPABILITY_POINTER) && !a->pointer) {
        a->pointer = wl_seat_get_pointer(seat);
        wl_pointer_add_listener(a->pointer, &pointer_listener, a);
    }
}

static const struct wl_seat_listener seat_listener = {.capabilities = seat_caps};

static void global(void *data, struct wl_registry *reg, uint32_t name, const char *iface, uint32_t version) {
    struct app *a = data;
    (void)version;
    if (!strcmp(iface, wl_compositor_interface.name))
        a->compositor = wl_registry_bind(reg, name, &wl_compositor_interface, 4);
    else if (!strcmp(iface, wl_shm_interface.name))
        a->shm = wl_registry_bind(reg, name, &wl_shm_interface, 1);
    else if (!strcmp(iface, xdg_wm_base_interface.name))
        a->wm = wl_registry_bind(reg, name, &xdg_wm_base_interface, 1);
    else if (!strcmp(iface, wl_seat_interface.name))
        a->seat = wl_registry_bind(reg, name, &wl_seat_interface, 1);
}

static void global_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data;
    (void)reg;
    (void)name;
}

static const struct wl_registry_listener registry_listener = {global, global_remove};

int main(int argc, char **argv) {
    struct app a;
    struct wl_display *display;
    struct wl_registry *reg;
    struct xdg_surface *xdg;
    struct xdg_toplevel *top;
    int i;

    printf("wlkiosk: started with %d arguments:", argc - 1);
    for (i = 1; i < argc; i++)
        printf(" [%s]", argv[i]);
    printf("\n");
    fflush(stdout);
    for (i = 1; i < argc; i++) {
        if (!strncmp(argv[i], "crash-file=", 11) && access(argv[i] + 11, F_OK) == 0) {
            printf("wlkiosk: %s exists; crashing\n", argv[i] + 11);
            fflush(stdout);
            return 3;
        }
    }
    memset(&a, 0, sizeof(a));
    a.width = 480;
    a.height = 320;
    a.running = 1;
    display = wl_display_connect(NULL);
    if (!display) {
        printf("wlkiosk: cannot connect to the Wayland display (%s)\n", strerror(errno));
        fflush(stdout);
        return 1;
    }
    reg = wl_display_get_registry(display);
    wl_registry_add_listener(reg, &registry_listener, &a);
    wl_display_roundtrip(display);
    if (!a.compositor || !a.shm || !a.wm) {
        printf("wlkiosk: the compositor lacks wl_compositor, wl_shm or xdg_wm_base\n");
        fflush(stdout);
        return 1;
    }
    xdg_wm_base_add_listener(a.wm, &wm_listener, &a);
    if (a.seat)
        wl_seat_add_listener(a.seat, &seat_listener, &a);
    a.surface = wl_compositor_create_surface(a.compositor);
    xdg = xdg_wm_base_get_xdg_surface(a.wm, a.surface);
    xdg_surface_add_listener(xdg, &xdg_listener, &a);
    top = xdg_surface_get_toplevel(xdg);
    xdg_toplevel_add_listener(top, &top_listener, &a);
    xdg_toplevel_set_title(top, "Kiosk Wayland Test");
    xdg_toplevel_set_app_id(top, "wlkiosk");
    wl_surface_commit(a.surface);
    printf("wlkiosk: connected to the Wayland display\n");
    fflush(stdout);
    while (a.running && wl_display_dispatch(display) != -1) {
    }
    printf("wlkiosk: %s\n", a.running ? "lost the Wayland display" : "closed");
    fflush(stdout);
    wl_display_disconnect(display);
    return a.running ? 1 : 0;
}
