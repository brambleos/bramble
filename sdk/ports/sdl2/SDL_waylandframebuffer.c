/*
  Simple DirectMedia Layer
  Copyright (C) 1997-2025 Sam Lantinga <slouken@libsdl.org>

  This software is provided 'as-is', without any express or implied
  warranty.  In no event will the authors be held liable for any damages
  arising from the use of this software.

  Permission is granted to anyone to use this software for any purpose,
  including commercial applications, and to alter it and redistribute it
  freely, subject to the following restrictions:

  1. The origin of this software must not be misrepresented; you must not
     claim that you wrote the original software. If you use this software
     in a product, an acknowledgment in the product documentation would be
     appreciated but is not required.
  2. Altered source versions must be plainly marked as such, and must not be
     misrepresented as being the original software.
  3. This notice may not be removed or altered from any source distribution.

  This file is not part of SDL 2.32.10: it was added for Bramble, so that
  SDL_GetWindowSurface and the software renderer work on a Wayland
  compositor without OpenGL, by presenting through wl_shm buffers.
*/
#include "../../SDL_internal.h"

#ifdef SDL_VIDEO_DRIVER_WAYLAND

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <unistd.h>

#include "../SDL_sysvideo.h"
#include "SDL_waylanddyn.h"
#include "SDL_waylandvideo.h"
#include "SDL_waylandwindow.h"
#include "SDL_waylandframebuffer.h"

#define FB_KEY "SDL.wayland.framebuffer"
#define FB_COUNT 2

typedef struct
{
    struct wl_buffer *buffer[FB_COUNT];
    int busy[FB_COUNT];
    void *map;
    size_t size;
    int width, height, stride;
    Uint32 *shadow;
} Wayland_Framebuffer;

static void fb_release(void *data, struct wl_buffer *buffer)
{
    int *busy = data;
    *busy = 0;
}

static const struct wl_buffer_listener fb_listener = {
    fb_release
};

static void fb_free(Wayland_Framebuffer *fb)
{
    int i;
    if (!fb) {
        return;
    }
    for (i = 0; i < FB_COUNT; i++) {
        if (fb->buffer[i]) {
            wl_buffer_destroy(fb->buffer[i]);
        }
    }
    if (fb->map && fb->map != MAP_FAILED) {
        munmap(fb->map, fb->size);
    }
    SDL_free(fb->shadow);
    SDL_free(fb);
}

static int fb_memfd(size_t size)
{
    int fd = -1;
#ifdef HAVE_MEMFD_CREATE
    fd = memfd_create("SDL-framebuffer", MFD_CLOEXEC);
#endif
    if (fd < 0) {
        char path[PATH_MAX];
        const char *dir = SDL_getenv("XDG_RUNTIME_DIR");
        if (!dir) {
            return -1;
        }
        SDL_snprintf(path, sizeof(path), "%s/sdl-framebuffer-XXXXXX", dir);
        fd = mkostemp(path, O_CLOEXEC);
        if (fd < 0) {
            return -1;
        }
        unlink(path);
    }
    if (ftruncate(fd, (off_t)size) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

void Wayland_DestroyWindowFramebuffer(_THIS, SDL_Window *window)
{
    fb_free(SDL_SetWindowData(window, FB_KEY, NULL));
}

int Wayland_CreateWindowFramebuffer(_THIS, SDL_Window *window, Uint32 *format, void **pixels, int *pitch)
{
    SDL_VideoData *video = _this->driverdata;
    SDL_WindowData *data = window->driverdata;
    Wayland_Framebuffer *fb;
    struct wl_shm_pool *pool;
    int fd, i, w, h;

    Wayland_DestroyWindowFramebuffer(_this, window);
    if (!video->shm) {
        return SDL_SetError("The compositor has no wl_shm");
    }
    w = data->drawable_width > 0 ? data->drawable_width : window->w;
    h = data->drawable_height > 0 ? data->drawable_height : window->h;
    if (w < 1) {
        w = 1;
    }
    if (h < 1) {
        h = 1;
    }
    fb = SDL_calloc(1, sizeof(*fb));
    if (!fb) {
        return SDL_OutOfMemory();
    }
    fb->width = w;
    fb->height = h;
    fb->stride = w * 4;
    fb->size = (size_t)fb->stride * h * FB_COUNT;
    fb->shadow = SDL_calloc(1, (size_t)fb->stride * h);
    if (!fb->shadow) {
        fb_free(fb);
        return SDL_OutOfMemory();
    }
    fd = fb_memfd(fb->size);
    if (fd < 0) {
        fb_free(fb);
        return SDL_SetError("Could not create the framebuffer's shared memory");
    }
    fb->map = mmap(NULL, fb->size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (fb->map == MAP_FAILED) {
        close(fd);
        fb_free(fb);
        return SDL_SetError("Could not map the framebuffer's shared memory");
    }
    pool = wl_shm_create_pool(video->shm, fd, (int32_t)fb->size);
    for (i = 0; i < FB_COUNT; i++) {
        fb->buffer[i] = wl_shm_pool_create_buffer(pool, i * fb->stride * h, w, h, fb->stride, WL_SHM_FORMAT_XRGB8888);
        wl_buffer_add_listener(fb->buffer[i], &fb_listener, &fb->busy[i]);
    }
    wl_shm_pool_destroy(pool);
    close(fd);
    SDL_SetWindowData(window, FB_KEY, fb);
    *format = SDL_PIXELFORMAT_RGB888;
    *pixels = fb->shadow;
    *pitch = fb->stride;
    return 0;
}

int Wayland_UpdateWindowFramebuffer(_THIS, SDL_Window *window, const SDL_Rect *rects, int numrects)
{
    SDL_VideoData *video = _this->driverdata;
    SDL_WindowData *data = window->driverdata;
    Wayland_Framebuffer *fb = SDL_GetWindowData(window, FB_KEY);
    int i, free_one = -1, tries;

    if (!fb) {
        return SDL_SetError("The window has no framebuffer");
    }
    for (tries = 0; tries < 100 && free_one < 0; tries++) {
        for (i = 0; i < FB_COUNT; i++) {
            if (!fb->busy[i]) {
                free_one = i;
                break;
            }
        }
        if (free_one < 0 && WAYLAND_wl_display_roundtrip(video->display) < 0) {
            return SDL_SetError("Lost the Wayland connection");
        }
    }
    if (free_one < 0) {
        return 0;
    }
    SDL_memcpy((Uint8 *)fb->map + (size_t)free_one * fb->stride * fb->height, fb->shadow, (size_t)fb->stride * fb->height);
    fb->busy[free_one] = 1;
    wl_surface_attach(data->surface, fb->buffer[free_one], 0, 0);
    if (wl_proxy_get_version((struct wl_proxy *)data->surface) >= WL_SURFACE_DAMAGE_BUFFER_SINCE_VERSION) {
        for (i = 0; i < numrects; i++) {
            wl_surface_damage_buffer(data->surface, rects[i].x, rects[i].y, rects[i].w, rects[i].h);
        }
        if (numrects == 0) {
            wl_surface_damage_buffer(data->surface, 0, 0, fb->width, fb->height);
        }
    } else {
        wl_surface_damage(data->surface, 0, 0, window->w, window->h);
    }
    wl_surface_commit(data->surface);
    WAYLAND_wl_display_flush(video->display);
    return 0;
}

#endif
