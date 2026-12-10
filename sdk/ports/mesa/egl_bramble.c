#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "eglconfig.h"
#include "eglcontext.h"
#include "eglcurrent.h"
#include "egldevice.h"
#include "egldisplay.h"
#include "egldriver.h"
#include "egllog.h"
#include "eglsurface.h"
#include "egltypedefs.h"

#include "frontend/api.h"
#include "frontend/sw_winsys.h"
#include "frontend/winsys_handle.h"
#include "main/glthread.h"
#include "pipe/p_context.h"
#include "pipe/p_defines.h"
#ifdef HAVE_LLVMPIPE
#include "llvmpipe/lp_public.h"
#endif
#include "pipe/p_screen.h"
#include "softpipe/sp_public.h"
#include "state_tracker/st_context.h"
#include "util/format/u_format.h"
#include "util/u_atomic.h"
#include "util/u_inlines.h"
#include "util/u_memory.h"
#include "util/os_time.h"
#include "util/driconf.h"
#include "util/xmlconfig.h"

#include <unistd.h>
#include <xf86drm.h>

#include "EGL/eglbramble.h"
#include "../../include/bramble.h"

#define BRAMBLE_WIN_PRESENT 1026
#define BRAMBLE_GPU_PATH "/dev/dri/card0"

struct renderonly;
struct pipe_screen_config;
struct pipe_screen *vc4_screen_create(int fd, const struct pipe_screen_config *config, struct renderonly *ro);
struct pipe_screen *v3d_screen_create(int fd, const struct pipe_screen_config *config, struct renderonly *ro);

static const driOptionDescription bramble_v3d_driconf[] = {
#include "v3d/driinfo_v3d.h"
};

struct bramble_map {
    struct bw_surface shm;
    int refs;
};

struct bramble_dt {
    enum pipe_format format;
    unsigned width;
    unsigned height;
    unsigned stride;
    void *data;
    struct bramble_map *map;
};

struct bramble_display {
    struct sw_winsys ws;
    struct pipe_frontend_screen fscreen;
    int refs;
    bool hw;
    const char *driver;
    unsigned rows;
};

struct bramble_config {
    _EGLConfig base;
    struct st_visual visual;
};

struct bramble_context {
    _EGLContext base;
    struct st_context *st;
};

struct bramble_surface {
    _EGLSurface base;
    struct pipe_frontend_drawable drawable;
    struct st_visual visual;
    struct bramble_display *bd;
    struct bramble_egl_window *win;
    unsigned width;
    unsigned height;
    unsigned want_width;
    unsigned want_height;
    struct pipe_resource *textures[ST_ATTACHMENT_COUNT];
    struct bramble_map *map;
    struct pipe_resource *shared[BW_SURFACE_BUFFERS];
    bool copy;
};

_EGL_DRIVER_STANDARD_TYPECASTS(bramble)

static uint32_t bramble_drawable_ids;

static void bramble_map_put(struct bramble_map *m)
{
    if (m && p_atomic_dec_zero(&m->refs)) {
        bw_surface_close(&m->shm);
        free(m);
    }
}

static bool bramble_ws_format_ok(struct sw_winsys *ws, unsigned usage, enum pipe_format format)
{
    (void)ws;
    (void)usage;
    return format == PIPE_FORMAT_B8G8R8A8_UNORM || format == PIPE_FORMAT_B8G8R8X8_UNORM;
}

static struct sw_displaytarget *bramble_ws_create(struct sw_winsys *ws, unsigned usage, enum pipe_format format,
                                                  unsigned width, unsigned height, unsigned alignment,
                                                  const void *front, unsigned *stride)
{
    struct bramble_dt *dt = CALLOC_STRUCT(bramble_dt);
    (void)ws;
    (void)usage;
    (void)front;
    if (!dt)
        return NULL;
    if (alignment < 64)
        alignment = 64;
    dt->format = format;
    dt->width = width;
    dt->height = height;
    dt->stride = align(util_format_get_stride(format, width), alignment);
    dt->data = align_malloc((size_t)dt->stride * util_format_get_nblocksy(format, height), alignment);
    if (!dt->data) {
        FREE(dt);
        return NULL;
    }
    memset(dt->data, 0, (size_t)dt->stride * util_format_get_nblocksy(format, height));
    *stride = dt->stride;
    return (struct sw_displaytarget *)dt;
}

static void *bramble_ws_map(struct sw_winsys *ws, struct sw_displaytarget *d, unsigned flags)
{
    (void)ws;
    (void)flags;
    return ((struct bramble_dt *)d)->data;
}

static void bramble_ws_unmap(struct sw_winsys *ws, struct sw_displaytarget *d)
{
    (void)ws;
    (void)d;
}

static void bramble_ws_display(struct sw_winsys *ws, struct sw_displaytarget *d, void *private, unsigned nboxes,
                               struct pipe_box *box)
{
    struct bramble_dt *dt = (struct bramble_dt *)d;
    struct bramble_egl_window *win = private;
    unsigned w, h;
    (void)ws;
    (void)nboxes;
    (void)box;
    if (!win || win->id <= 0)
        return;
    w = win->width > 0 ? MIN2(dt->width, (unsigned)win->width) : dt->width;
    h = win->height > 0 ? MIN2(dt->height, (unsigned)win->height) : dt->height;
    bramble_syscall6(BRAMBLE_WIN_PRESENT, win->id, (long)dt->data, w, h, dt->stride / 4, 0);
}

static void bramble_ws_destroy_dt(struct sw_winsys *ws, struct sw_displaytarget *d)
{
    struct bramble_dt *dt = (struct bramble_dt *)d;
    (void)ws;
    if (dt->map)
        bramble_map_put(dt->map);
    else
        align_free(dt->data);
    FREE(dt);
}

static struct sw_displaytarget *bramble_ws_from_handle(struct sw_winsys *ws, const struct pipe_resource *templat,
                                                       struct winsys_handle *handle, unsigned *stride)
{
    struct bramble_map *m = handle ? handle->com_obj : NULL;
    struct bramble_dt *dt;
    if (!m || handle->type != WINSYS_HANDLE_TYPE_SHMID || !bramble_ws_format_ok(ws, 0, templat->format) ||
        handle->offset + (unsigned long)handle->stride * templat->height0 > m->shm.size * BW_SURFACE_BUFFERS)
        return NULL;
    dt = CALLOC_STRUCT(bramble_dt);
    if (!dt)
        return NULL;
    dt->format = templat->format;
    dt->width = templat->width0;
    dt->height = templat->height0;
    dt->stride = handle->stride;
    dt->data = (char *)m->shm.base + handle->offset;
    dt->map = m;
    p_atomic_inc(&m->refs);
    *stride = dt->stride;
    return (struct sw_displaytarget *)dt;
}

static bool bramble_ws_get_handle(struct sw_winsys *ws, struct sw_displaytarget *d, struct winsys_handle *handle)
{
    (void)ws;
    (void)d;
    (void)handle;
    return false;
}

static void bramble_ws_destroy(struct sw_winsys *ws)
{
    (void)ws;
}

static void bramble_shm_drop(struct bramble_surface *s)
{
    unsigned i;
    for (i = 0; i < BW_SURFACE_BUFFERS; i++)
        pipe_resource_reference(&s->shared[i], NULL);
}

static void *bramble_shm_back(struct bramble_surface *s, unsigned width, unsigned height, unsigned *stride)
{
    struct bramble_map *m = s->map;
    if (s->copy || !s->win || s->win->id <= 0)
        return NULL;
    if (!m || (unsigned)m->shm.width != width || (unsigned)m->shm.height != height) {
        m = calloc(1, sizeof *m);
        if (!m || bw_surface_open(&m->shm, s->win->id, (int)width, (int)height, (int)align(width, 16)) != 0) {
            free(m);
            s->copy = true;
            return NULL;
        }
        m->refs = 1;
        bramble_map_put(s->map);
        s->map = m;
    }
    *stride = (unsigned)m->shm.stride * 4;
    return bw_surface_pixels(&m->shm);
}

static bool bramble_shm_present(struct bramble_surface *s)
{
    struct bw_surface *shm = &s->map->shm;
    void *was = bw_surface_pixels(shm);
    if (bw_surface_present(shm, 0, 0, 0, 0) != 0) {
        bramble_syscall6(BRAMBLE_WIN_PRESENT, s->win->id, (long)was, shm->width, shm->height, shm->stride, 0);
        s->copy = true;
        return false;
    }
    if (s->base.SwapBehavior == EGL_BUFFER_PRESERVED)
        memcpy(bw_surface_pixels(shm), was, shm->size);
    return true;
}

static struct pipe_resource *bramble_shared_texture(struct bramble_surface *s, const struct pipe_resource *templat)
{
    struct pipe_screen *screen = s->bd->fscreen.screen;
    struct winsys_handle wh;
    unsigned stride, i;
    if (s->bd->hw || templat->height0 % s->bd->rows)
        return NULL;
    if (!s->shared[0]) {
        if (!bramble_shm_back(s, templat->width0, templat->height0, &stride))
            return NULL;
        for (i = 0; i < BW_SURFACE_BUFFERS; i++) {
            memset(&wh, 0, sizeof wh);
            wh.type = WINSYS_HANDLE_TYPE_SHMID;
            wh.stride = stride;
            wh.offset = (unsigned)(s->map->shm.size * i);
            wh.com_obj = s->map;
            s->shared[i] = screen->resource_from_handle(screen, templat, &wh, PIPE_HANDLE_USAGE_FRAMEBUFFER_WRITE);
            if (!s->shared[i]) {
                bramble_shm_drop(s);
                bramble_map_put(s->map);
                s->map = NULL;
                s->copy = true;
                return NULL;
            }
        }
    }
    return s->shared[s->map->shm.back];
}

static void bramble_size_from_window(struct bramble_surface *s)
{
    unsigned w, h;
    if (!s->win)
        return;
    w = s->win->width > 0 ? (unsigned)s->win->width : 1;
    h = s->win->height > 0 ? (unsigned)s->win->height : 1;
    if (w != s->want_width || h != s->want_height) {
        s->want_width = w;
        s->want_height = h;
        s->base.Width = (EGLint)w;
        s->base.Height = (EGLint)h;
        p_atomic_inc(&s->drawable.stamp);
    }
}

static void bramble_present_hw(struct pipe_context *pipe, struct pipe_resource *tex, struct bramble_egl_window *win)
{
    struct pipe_transfer *t = NULL;
    void *map;
    if (!pipe || !win || win->id <= 0)
        return;
    map = pipe_texture_map(pipe, tex, 0, 0, PIPE_MAP_READ, 0, 0, tex->width0, tex->height0, &t);
    if (!map)
        return;
    bramble_syscall6(BRAMBLE_WIN_PRESENT, win->id, (long)map, tex->width0, tex->height0, t->stride / 4, 0);
    pipe_texture_unmap(pipe, t);
}

static void bramble_present(struct bramble_surface *s, struct pipe_context *pipe, struct pipe_resource *tex)
{
    struct pipe_screen *screen = s->bd->fscreen.screen;
    if (!tex || !s->win)
        return;
    if (s->bd->hw)
        bramble_present_hw(pipe, tex, s->win);
    else
        screen->flush_frontbuffer(screen, pipe, tex, 0, 0, s->win, 0, NULL);
}

static bool bramble_drawable_validate(struct st_context *st, struct pipe_frontend_drawable *drawable,
                                      const enum st_attachment_type *statts, unsigned count,
                                      struct pipe_resource **out, struct pipe_resource **resolve)
{
    struct bramble_surface *s = (struct bramble_surface *)((char *)drawable - offsetof(struct bramble_surface, drawable));
    struct pipe_screen *screen = s->bd->fscreen.screen;
    struct pipe_resource templat;
    unsigned i;
    (void)st;
    (void)resolve;
    if (s->width != s->want_width || s->height != s->want_height) {
        for (i = 0; i < ST_ATTACHMENT_COUNT; i++)
            pipe_resource_reference(&s->textures[i], NULL);
        bramble_shm_drop(s);
        s->width = s->want_width;
        s->height = s->want_height;
    }
    memset(&templat, 0, sizeof templat);
    templat.target = PIPE_TEXTURE_2D;
    templat.width0 = s->width;
    templat.height0 = s->height;
    templat.depth0 = 1;
    templat.array_size = 1;
    for (i = 0; i < count; i++) {
        enum st_attachment_type a = statts[i];
        if (!s->textures[a]) {
            if (a == ST_ATTACHMENT_DEPTH_STENCIL) {
                templat.format = s->visual.depth_stencil_format;
                templat.bind = PIPE_BIND_DEPTH_STENCIL;
            } else if (a == ST_ATTACHMENT_FRONT_LEFT || a == ST_ATTACHMENT_BACK_LEFT) {
                templat.format = s->visual.color_format;
                templat.bind = PIPE_BIND_RENDER_TARGET | PIPE_BIND_SAMPLER_VIEW;
                if (s->win)
                    templat.bind |= s->bd->hw ? PIPE_BIND_LINEAR : PIPE_BIND_DISPLAY_TARGET;
            } else {
                templat.format = PIPE_FORMAT_NONE;
            }
            if (a == ST_ATTACHMENT_BACK_LEFT && s->win && templat.format != PIPE_FORMAT_NONE)
                pipe_resource_reference(&s->textures[a], bramble_shared_texture(s, &templat));
            if (templat.format != PIPE_FORMAT_NONE && !s->textures[a]) {
                s->textures[a] = screen->resource_create(screen, &templat);
                if (!s->textures[a])
                    return false;
            }
        }
        pipe_resource_reference(&out[i], s->textures[a]);
    }
    return true;
}

static bool bramble_drawable_flush_front(struct st_context *st, struct pipe_frontend_drawable *drawable,
                                         enum st_attachment_type statt)
{
    struct bramble_surface *s = (struct bramble_surface *)((char *)drawable - offsetof(struct bramble_surface, drawable));
    if (statt != ST_ATTACHMENT_FRONT_LEFT)
        return false;
    bramble_present(s, st ? st->pipe : NULL, s->textures[statt]);
    return true;
}

static _EGLSurface *bramble_create_surface(_EGLDisplay *disp, EGLint type, _EGLConfig *conf, void *native,
                                           const EGLint *attribs)
{
    struct bramble_display *bd = bramble_display(disp);
    struct bramble_config *bc = bramble_config(conf);
    struct bramble_surface *s = calloc(1, sizeof *s);
    if (!s) {
        _eglError(EGL_BAD_ALLOC, "eglCreateSurface");
        return NULL;
    }
    if (!_eglInitSurface(&s->base, disp, type, conf, attribs, native)) {
        free(s);
        return NULL;
    }
    s->bd = bd;
    s->visual = bc->visual;
    s->visual.buffer_mask &= ~ST_ATTACHMENT_FRONT_LEFT_MASK;
    if (type == EGL_WINDOW_BIT) {
        s->win = native;
        s->visual.buffer_mask |= ST_ATTACHMENT_FRONT_LEFT_MASK;
        if (!s->win || s->win->id <= 0) {
            free(s);
            _eglError(EGL_BAD_NATIVE_WINDOW, "eglCreateWindowSurface");
            return NULL;
        }
    }
    s->drawable.visual = &s->visual;
    s->drawable.fscreen = &bd->fscreen;
    s->drawable.ID = p_atomic_inc_return(&bramble_drawable_ids);
    s->drawable.validate = bramble_drawable_validate;
    s->drawable.flush_front = bramble_drawable_flush_front;
    p_atomic_set(&s->drawable.stamp, 1);
    if (s->win) {
        bramble_size_from_window(s);
    } else {
        s->want_width = s->base.Width > 0 ? (unsigned)s->base.Width : 1;
        s->want_height = s->base.Height > 0 ? (unsigned)s->base.Height : 1;
    }
    return &s->base;
}

static _EGLSurface *bramble_create_window_surface(_EGLDisplay *disp, _EGLConfig *conf, void *native,
                                                  const EGLint *attribs)
{
    return bramble_create_surface(disp, EGL_WINDOW_BIT, conf, native, attribs);
}

static _EGLSurface *bramble_create_pbuffer_surface(_EGLDisplay *disp, _EGLConfig *conf, const EGLint *attribs)
{
    return bramble_create_surface(disp, EGL_PBUFFER_BIT, conf, NULL, attribs);
}

static EGLBoolean bramble_destroy_surface(_EGLDisplay *disp, _EGLSurface *surf)
{
    struct bramble_surface *s = bramble_surface(surf);
    unsigned i;
    (void)disp;
    if (!_eglPutSurface(surf))
        return EGL_TRUE;
    st_api_destroy_drawable(&s->drawable);
    for (i = 0; i < ST_ATTACHMENT_COUNT; i++)
        pipe_resource_reference(&s->textures[i], NULL);
    bramble_shm_drop(s);
    bramble_map_put(s->map);
    free(s);
    return EGL_TRUE;
}

static EGLBoolean bramble_swap_buffers(_EGLDisplay *disp, _EGLSurface *surf)
{
    struct bramble_surface *s = bramble_surface(surf);
    struct bramble_context *c = bramble_context(surf->CurrentContext);
    struct pipe_resource *back;
    struct pipe_fence_handle *fence = NULL;
    (void)disp;
    if (!c)
        return EGL_FALSE;
    _mesa_glthread_finish(c->st->ctx);
    back = s->textures[ST_ATTACHMENT_BACK_LEFT];
    if (back)
        c->st->pipe->flush_resource(c->st->pipe, back);
    st_context_flush(c->st, ST_FLUSH_FRONT | ST_FLUSH_END_OF_FRAME, s->shared[0] ? &fence : NULL, NULL, NULL);
    if (fence) {
        c->st->pipe->screen->fence_finish(c->st->pipe->screen, NULL, fence, OS_TIMEOUT_INFINITE);
        c->st->pipe->screen->fence_reference(c->st->pipe->screen, &fence, NULL);
    }
    if (back && s->win && s->shared[0] && back == s->shared[s->map->shm.back]) {
        bool shared = bramble_shm_present(s);
        pipe_resource_reference(&s->textures[ST_ATTACHMENT_BACK_LEFT], shared ? s->shared[s->map->shm.back] : NULL);
        if (!shared) {
            bramble_shm_drop(s);
            bramble_map_put(s->map);
            s->map = NULL;
        }
        p_atomic_inc(&s->drawable.stamp);
        st_context_invalidate_state(c->st, ST_INVALIDATE_FB_STATE);
    } else
        bramble_present(s, c->st->pipe, back);
    if (s->win) {
        unsigned w = s->want_width, h = s->want_height;
        bramble_size_from_window(s);
        if (w != s->want_width || h != s->want_height)
            st_context_invalidate_state(c->st, ST_INVALIDATE_FB_STATE);
    }
    return EGL_TRUE;
}

static EGLBoolean bramble_swap_interval(_EGLDisplay *disp, _EGLSurface *surf, EGLint interval)
{
    (void)disp;
    (void)surf;
    (void)interval;
    return EGL_TRUE;
}

static EGLBoolean bramble_destroy_context(_EGLDisplay *disp, _EGLContext *ctx)
{
    struct bramble_context *c = bramble_context(ctx);
    (void)disp;
    if (!_eglPutContext(ctx))
        return EGL_TRUE;
    _mesa_glthread_finish(c->st->ctx);
    st_context_flush(c->st, 0, NULL, NULL, NULL);
    st_destroy_context(c->st);
    free(c);
    return EGL_TRUE;
}

static _EGLContext *bramble_create_context(_EGLDisplay *disp, _EGLConfig *conf, _EGLContext *share,
                                           const EGLint *attribs)
{
    struct bramble_display *bd = bramble_display(disp);
    struct bramble_context *c = calloc(1, sizeof *c);
    struct st_context_attribs a;
    struct st_config_options options;
    enum st_context_error err = ST_CONTEXT_SUCCESS;
    int core = 0, compat = 0, es1 = 0, es2 = 0, version;
    if (!c) {
        _eglError(EGL_BAD_ALLOC, "eglCreateContext");
        return NULL;
    }
    if (!_eglInitContext(&c->base, disp, conf, share, attribs)) {
        free(c);
        return NULL;
    }
    memset(&a, 0, sizeof a);
    memset(&options, 0, sizeof options);
    st_api_query_versions(&bd->fscreen, &options, &core, &compat, &es1, &es2);
    version = c->base.ClientMajorVersion * 10 + c->base.ClientMinorVersion;
    if (c->base.ClientAPI == EGL_OPENGL_ES_API) {
        if (c->base.ClientMajorVersion == 1) {
            a.profile = API_OPENGLES;
            if (version > es1)
                goto bad_match;
        } else {
            a.profile = API_OPENGLES2;
            if (version > es2)
                goto bad_match;
        }
    } else if (c->base.ClientAPI == EGL_OPENGL_API) {
        if ((version >= 32 && c->base.Profile == EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT_KHR) || version == 31 ||
            (c->base.Flags & EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR))
            a.profile = API_OPENGL_CORE;
        else
            a.profile = API_OPENGL_COMPAT;
        if (a.profile == API_OPENGL_CORE && version == 31 && compat >= 31 && core < 31)
            a.profile = API_OPENGL_COMPAT;
        if (version > (a.profile == API_OPENGL_CORE ? core : compat))
            goto bad_match;
        a.major = c->base.ClientMajorVersion;
        a.minor = c->base.ClientMinorVersion;
        if (c->base.Flags & EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR)
            a.flags |= ST_CONTEXT_FLAG_FORWARD_COMPATIBLE;
    } else {
        free(c);
        _eglError(EGL_BAD_PARAMETER, "eglCreateContext");
        return NULL;
    }
    if (c->base.Flags & EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR)
        a.flags |= ST_CONTEXT_FLAG_DEBUG;
    if (c->base.Flags & EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR)
        a.context_flags |= PIPE_CONTEXT_ROBUST_BUFFER_ACCESS;
    if (c->base.NoError)
        a.flags |= ST_CONTEXT_FLAG_NO_ERROR;
    if (c->base.ReleaseBehavior == EGL_CONTEXT_RELEASE_BEHAVIOR_NONE_KHR)
        a.flags |= ST_CONTEXT_FLAG_RELEASE_NONE;
    if (conf)
        a.visual = bramble_config(conf)->visual;
    a.options = options;
    c->st = st_api_create_context(&bd->fscreen, &a, &err, share ? bramble_context(share)->st : NULL);
    if (!c->st) {
        free(c);
        _eglError(err == ST_CONTEXT_ERROR_NO_MEMORY ? EGL_BAD_ALLOC : EGL_BAD_MATCH, "eglCreateContext");
        return NULL;
    }
    c->st->frontend_context = c;
    return &c->base;

bad_match:
    free(c);
    _eglError(EGL_BAD_MATCH, "eglCreateContext");
    return NULL;
}

static void bramble_release(_EGLDisplay *disp)
{
    struct bramble_display *bd = bramble_display(disp);
    struct pipe_screen *screen;
    if (!bd || --bd->refs > 0)
        return;
    _eglCleanupDisplay(disp);
    screen = bd->fscreen.screen;
    st_screen_destroy(&bd->fscreen);
    screen->destroy(screen);
    disp->DriverData = NULL;
    free(bd);
}

static bool bramble_bind(_EGLContext *ctx, _EGLSurface *dsurf, _EGLSurface *rsurf)
{
    if (!ctx)
        return st_api_make_current(NULL, NULL, NULL);
    if (dsurf)
        bramble_size_from_window(bramble_surface(dsurf));
    if (rsurf && rsurf != dsurf)
        bramble_size_from_window(bramble_surface(rsurf));
    return st_api_make_current(bramble_context(ctx)->st, dsurf ? &bramble_surface(dsurf)->drawable : NULL,
                               rsurf ? &bramble_surface(rsurf)->drawable : NULL);
}

static EGLBoolean bramble_make_current(_EGLDisplay *disp, _EGLSurface *dsurf, _EGLSurface *rsurf, _EGLContext *ctx)
{
    _EGLContext *old_ctx, *tmp_ctx;
    _EGLSurface *old_dsurf, *old_rsurf, *tmp_dsurf, *tmp_rsurf;
    if (!_eglBindContext(ctx, dsurf, rsurf, &old_ctx, &old_dsurf, &old_rsurf))
        return EGL_FALSE;
    if (old_ctx == ctx && old_dsurf == dsurf && old_rsurf == rsurf) {
        _eglPutSurface(old_dsurf);
        _eglPutSurface(old_rsurf);
        _eglPutContext(old_ctx);
        return EGL_TRUE;
    }
    if (old_ctx) {
        struct bramble_context *o = bramble_context(old_ctx);
        _mesa_glthread_finish(o->st->ctx);
        st_context_flush(o->st, ST_FLUSH_FRONT, NULL, NULL, NULL);
    }
    if (!bramble_bind(ctx, dsurf, rsurf)) {
        _eglBindContext(old_ctx, old_dsurf, old_rsurf, &tmp_ctx, &tmp_dsurf, &tmp_rsurf);
        _eglPutSurface(tmp_dsurf);
        _eglPutSurface(tmp_rsurf);
        _eglPutContext(tmp_ctx);
        _eglPutSurface(old_dsurf);
        _eglPutSurface(old_rsurf);
        _eglPutContext(old_ctx);
        bramble_bind(old_ctx, old_dsurf, old_rsurf);
        return _eglError(EGL_BAD_MATCH, "eglMakeCurrent");
    }
    if (ctx)
        bramble_display(disp)->refs++;
    if (old_dsurf)
        bramble_destroy_surface(old_dsurf->Resource.Display, old_dsurf);
    if (old_rsurf)
        bramble_destroy_surface(old_rsurf->Resource.Display, old_rsurf);
    if (old_ctx) {
        _EGLDisplay *old_disp = old_ctx->Resource.Display;
        bramble_destroy_context(old_disp, old_ctx);
        bramble_release(old_disp);
    }
    return EGL_TRUE;
}

static void bramble_add_configs(_EGLDisplay *disp, struct pipe_screen *screen, EGLint renderable)
{
    static const struct {
        enum pipe_format format[2];
        int depth;
        int stencil;
    } ds[] = {
        {{PIPE_FORMAT_NONE, PIPE_FORMAT_NONE}, 0, 0},
        {{PIPE_FORMAT_Z16_UNORM, PIPE_FORMAT_NONE}, 16, 0},
        {{PIPE_FORMAT_Z24X8_UNORM, PIPE_FORMAT_X8Z24_UNORM}, 24, 0},
        {{PIPE_FORMAT_Z24_UNORM_S8_UINT, PIPE_FORMAT_S8_UINT_Z24_UNORM}, 24, 8},
    };
    static const enum pipe_format colors[] = {PIPE_FORMAT_B8G8R8A8_UNORM, PIPE_FORMAT_B8G8R8X8_UNORM};
    EGLint id = 1;
    unsigned c, d, f;
    int max = screen->caps.max_texture_2d_size;
    for (c = 0; c < sizeof colors / sizeof colors[0]; c++) {
        if (!screen->is_format_supported(screen, colors[c], PIPE_TEXTURE_2D, 0, 0, PIPE_BIND_RENDER_TARGET))
            continue;
        for (d = 0; d < sizeof ds / sizeof ds[0]; d++) {
            struct bramble_config *conf;
            enum pipe_format format = PIPE_FORMAT_NONE;
            for (f = 0; f < 2 && ds[d].depth; f++) {
                if (ds[d].format[f] != PIPE_FORMAT_NONE &&
                    screen->is_format_supported(screen, ds[d].format[f], PIPE_TEXTURE_2D, 0, 0, PIPE_BIND_DEPTH_STENCIL)) {
                    format = ds[d].format[f];
                    break;
                }
            }
            if (ds[d].depth && format == PIPE_FORMAT_NONE)
                continue;
            conf = calloc(1, sizeof *conf);
            if (!conf)
                return;
            _eglInitConfig(&conf->base, disp, id);
            conf->base.RedSize = 8;
            conf->base.GreenSize = 8;
            conf->base.BlueSize = 8;
            conf->base.AlphaSize = colors[c] == PIPE_FORMAT_B8G8R8A8_UNORM ? 8 : 0;
            conf->base.BufferSize = 24 + conf->base.AlphaSize;
            conf->base.ColorBufferType = EGL_RGB_BUFFER;
            conf->base.DepthSize = ds[d].depth;
            conf->base.StencilSize = ds[d].stencil;
            conf->base.ConfigCaveat = EGL_NONE;
            conf->base.NativeRenderable = EGL_TRUE;
            conf->base.NativeVisualID = 0;
            conf->base.NativeVisualType = EGL_NONE;
            conf->base.RenderableType = renderable;
            conf->base.Conformant = renderable;
            conf->base.SurfaceType = EGL_WINDOW_BIT | EGL_PBUFFER_BIT | EGL_SWAP_BEHAVIOR_PRESERVED_BIT;
            conf->base.MaxPbufferWidth = max;
            conf->base.MaxPbufferHeight = max;
            conf->base.MaxPbufferPixels = max * max;
            conf->base.MinSwapInterval = 0;
            conf->base.MaxSwapInterval = 1;
            conf->visual.color_format = colors[c];
            conf->visual.depth_stencil_format = format;
            conf->visual.accum_format = PIPE_FORMAT_NONE;
            conf->visual.buffer_mask = ST_ATTACHMENT_FRONT_LEFT_MASK | ST_ATTACHMENT_BACK_LEFT_MASK |
                                       (format != PIPE_FORMAT_NONE ? ST_ATTACHMENT_DEPTH_STENCIL_MASK : 0);
            if (!_eglValidateConfig(&conf->base, EGL_FALSE)) {
                _eglLog(_EGL_WARNING, "bramble: config %d is not valid", id);
                free(conf);
                continue;
            }
            _eglLinkConfig(&conf->base);
            id++;
        }
    }
}

static const char *bramble_driver_wanted(void)
{
    const char *driver = getenv("BRAMBLE_GL_DRIVER");
    return driver && *driver ? driver : getenv("GALLIUM_DRIVER");
}

static bool bramble_want_hw(void)
{
    const char *driver = bramble_driver_wanted();
    const char *soft = getenv("LIBGL_ALWAYS_SOFTWARE");
    if (driver && (strcmp(driver, "softpipe") == 0 || strcmp(driver, "llvmpipe") == 0))
        return false;
    return !(soft && *soft && strcmp(soft, "0") != 0);
}

static struct pipe_screen *bramble_v3d_screen(int fd)
{
    static driOptionCache info, cache;
    struct pipe_screen_config config;
    if (!info.info) {
        driParseOptionInfo(&info, bramble_v3d_driconf, ARRAY_SIZE(bramble_v3d_driconf));
        driParseConfigFiles(&cache, &info, &(driConfigFileParseParams){.driverName = "v3d"});
    }
    memset(&config, 0, sizeof config);
    config.options = &cache;
    config.options_info = &info;
    return v3d_screen_create(fd, &config, NULL);
}

static struct pipe_screen *bramble_hw_screen(const char **driver)
{
    struct pipe_screen *screen = NULL;
    drmVersionPtr version;
    int fd;
    if (!bramble_want_hw())
        return NULL;
    fd = open(BRAMBLE_GPU_PATH, O_RDWR | O_CLOEXEC);
    if (fd < 0)
        return NULL;
    version = drmGetVersion(fd);
    if (version && strcmp(version->name, "v3d") == 0) {
        *driver = "v3d";
        screen = bramble_v3d_screen(fd);
    } else if (version && strcmp(version->name, "vc4") == 0) {
        *driver = "vc4";
        screen = vc4_screen_create(fd, NULL, NULL);
    } else {
        close(fd);
    }
    drmFreeVersion(version);
    return screen;
}

static struct pipe_screen *bramble_sw_screen(struct bramble_display *bd)
{
    struct pipe_screen *screen = NULL;
#ifdef HAVE_LLVMPIPE
    const char *want = bramble_driver_wanted();
    if (!want || strcmp(want, "softpipe") != 0) {
        screen = llvmpipe_create_screen(&bd->ws);
        bd->driver = "llvmpipe";
        bd->rows = 4;
    }
#endif
    if (!screen) {
        screen = softpipe_create_screen(&bd->ws);
        bd->driver = "softpipe";
        bd->rows = 1;
    }
    return screen;
}

static EGLBoolean bramble_initialize(_EGLDisplay *disp)
{
    struct bramble_display *bd = bramble_display(disp);
    struct pipe_screen *screen;
    struct st_config_options options;
    int core = 0, compat = 0, es1 = 0, es2 = 0;
    EGLint renderable = 0;
    if (bd) {
        bd->refs++;
        return EGL_TRUE;
    }
    switch (disp->Platform) {
    case _EGL_PLATFORM_BRAMBLE:
    case _EGL_PLATFORM_SURFACELESS:
        break;
    case _EGL_PLATFORM_DEVICE:
        if (!disp->PlatformDisplay || !_eglDeviceSupports(disp->PlatformDisplay, _EGL_DEVICE_SOFTWARE))
            return _eglError(EGL_NOT_INITIALIZED, "eglInitialize");
        break;
    default:
        return _eglError(EGL_NOT_INITIALIZED, "eglInitialize");
    }
    bd = calloc(1, sizeof *bd);
    if (!bd)
        return _eglError(EGL_BAD_ALLOC, "eglInitialize");
    bd->refs = 1;
    bd->ws.destroy = bramble_ws_destroy;
    bd->ws.is_displaytarget_format_supported = bramble_ws_format_ok;
    bd->ws.displaytarget_create = bramble_ws_create;
    bd->ws.displaytarget_from_handle = bramble_ws_from_handle;
    bd->ws.displaytarget_get_handle = bramble_ws_get_handle;
    bd->ws.displaytarget_map = bramble_ws_map;
    bd->ws.displaytarget_unmap = bramble_ws_unmap;
    bd->ws.displaytarget_display = bramble_ws_display;
    bd->ws.displaytarget_destroy = bramble_ws_destroy_dt;
    bd->driver = "softpipe";
    bd->rows = 1;
    screen = disp->Platform == _EGL_PLATFORM_DEVICE ? NULL : bramble_hw_screen(&bd->driver);
    bd->hw = screen != NULL;
    if (!screen)
        screen = bramble_sw_screen(bd);
    if (!screen) {
        free(bd);
        return _eglError(EGL_NOT_INITIALIZED, "eglInitialize");
    }
    bd->fscreen.screen = screen;
    memset(&options, 0, sizeof options);
    st_api_query_versions(&bd->fscreen, &options, &core, &compat, &es1, &es2);
    disp->ClientAPIs = 0;
    if (core || compat) {
        disp->ClientAPIs |= EGL_OPENGL_BIT;
        renderable |= EGL_OPENGL_BIT;
    }
    if (es1) {
        disp->ClientAPIs |= EGL_OPENGL_ES_BIT;
        renderable |= EGL_OPENGL_ES_BIT;
    }
    if (es2 >= 20) {
        disp->ClientAPIs |= EGL_OPENGL_ES2_BIT;
        renderable |= EGL_OPENGL_ES2_BIT;
    }
    if (es2 >= 30) {
        disp->ClientAPIs |= EGL_OPENGL_ES3_BIT_KHR;
        renderable |= EGL_OPENGL_ES3_BIT_KHR;
    }
    disp->Extensions.KHR_create_context = EGL_TRUE;
    disp->Extensions.KHR_create_context_no_error = EGL_TRUE;
    disp->Extensions.KHR_no_config_context = EGL_TRUE;
    disp->Extensions.KHR_surfaceless_context = EGL_TRUE;
    disp->Extensions.KHR_context_flush_control = EGL_TRUE;
    disp->Extensions.MESA_query_driver = EGL_TRUE;
    disp->DriverData = bd;
    if (!disp->Device)
        disp->Device = _eglFindDevice(-1, true);
    bramble_add_configs(disp, screen, renderable);
    if (!_eglGetArraySize(disp->Configs)) {
        disp->DriverData = NULL;
        st_screen_destroy(&bd->fscreen);
        screen->destroy(screen);
        free(bd);
        return _eglError(EGL_NOT_INITIALIZED, "eglInitialize");
    }
    return EGL_TRUE;
}

static EGLBoolean bramble_terminate(_EGLDisplay *disp)
{
    _eglReleaseDisplayResources(disp);
    bramble_release(disp);
    return EGL_TRUE;
}

static const char *bramble_query_driver_name(_EGLDisplay *disp)
{
    struct bramble_display *bd = bramble_display(disp);
    return bd ? bd->driver : "softpipe";
}

static char *bramble_query_driver_config(_EGLDisplay *disp)
{
    (void)disp;
    return strdup("");
}

const _EGLDriver _eglDriver = {
    .Initialize = bramble_initialize,
    .Terminate = bramble_terminate,
    .CreateContext = bramble_create_context,
    .DestroyContext = bramble_destroy_context,
    .MakeCurrent = bramble_make_current,
    .CreateWindowSurface = bramble_create_window_surface,
    .CreatePbufferSurface = bramble_create_pbuffer_surface,
    .DestroySurface = bramble_destroy_surface,
    .SwapBuffers = bramble_swap_buffers,
    .SwapInterval = bramble_swap_interval,
    .QueryDriverName = bramble_query_driver_name,
    .QueryDriverConfig = bramble_query_driver_config,
};
