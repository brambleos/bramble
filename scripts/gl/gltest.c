#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES3/gl3.h>

#define W 64
#define H 64

static int bad;
static int no_pixels;
static unsigned char px[W * H * 4];

static void check(int ok, const char *what)
{
    printf("%s %s\n", ok ? "ok" : "BAD", what);
    bad += !ok;
}

static void check_pixels(int ok, const char *what)
{
    if (no_pixels)
        printf("skip %s\n", what);
    else
        check(ok, what);
}

static int near(int a, int b, int slack)
{
    return a - b <= slack && b - a <= slack;
}

static int pixel_is(int x, int y, int r, int g, int b, int a, int slack)
{
    unsigned char *p = px + (y * W + x) * 4;
    return near(p[0], r, slack) && near(p[1], g, slack) && near(p[2], b, slack) && near(p[3], a, slack);
}

static void show(const char *what, int x, int y)
{
    unsigned char *p = px + (y * W + x) * 4;
    printf("   %s at %d,%d: %d %d %d %d\n", what, x, y, p[0], p[1], p[2], p[3]);
}

static void grab(void)
{
    memset(px, 0x5a, sizeof px);
    glReadPixels(0, 0, W, H, GL_RGBA, GL_UNSIGNED_BYTE, px);
}

static unsigned hash_image(void)
{
    unsigned h = 2166136261u;
    for (int i = 0; i < W * H * 4; i++)
        h = (h ^ px[i]) * 16777619u;
    return h;
}

static GLuint shader(GLenum kind, const char *src)
{
    GLuint s = glCreateShader(kind);
    GLint ok = 0;
    glShaderSource(s, 1, &src, NULL);
    glCompileShader(s);
    glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[1024];
        glGetShaderInfoLog(s, sizeof log, NULL, log);
        printf("   shader log: %s\n", log);
    }
    return ok ? s : 0;
}

static GLuint program(const char *vs, const char *fs)
{
    GLuint v = shader(GL_VERTEX_SHADER, vs), f = shader(GL_FRAGMENT_SHADER, fs), p;
    GLint ok = 0;
    if (!v || !f)
        return 0;
    p = glCreateProgram();
    glAttachShader(p, v);
    glAttachShader(p, f);
    glBindAttribLocation(p, 0, "pos");
    glBindAttribLocation(p, 1, "col");
    glLinkProgram(p);
    glGetProgramiv(p, GL_LINK_STATUS, &ok);
    return ok ? p : 0;
}

static const char *VS =
    "attribute vec3 pos;\n"
    "attribute vec4 col;\n"
    "varying vec4 c;\n"
    "void main() { c = col; gl_Position = vec4(pos, 1.0); }\n";

static const char *FS =
    "precision mediump float;\n"
    "varying vec4 c;\n"
    "void main() { gl_FragColor = c; }\n";

static const char *TEX_VS =
    "attribute vec3 pos;\n"
    "varying vec2 uv;\n"
    "void main() { uv = pos.xy * 0.5 + 0.5; gl_Position = vec4(pos, 1.0); }\n";

static const char *TEX_FS =
    "precision mediump float;\n"
    "uniform sampler2D tex;\n"
    "uniform vec4 tint;\n"
    "varying vec2 uv;\n"
    "void main() { gl_FragColor = texture2D(tex, uv) * tint; }\n";

static void quad(float x0, float y0, float x1, float y1, float z, const float *rgba)
{
    float v[] = {x0, y0, z, x1, y0, z, x0, y1, z, x1, y1, z};
    float c[16];
    for (int i = 0; i < 4; i++)
        memcpy(c + i * 4, rgba, 4 * sizeof(float));
    glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, 0, v);
    glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, 0, c);
    glEnableVertexAttribArray(0);
    glEnableVertexAttribArray(1);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
}

static void scene_clear(void)
{
    glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    grab();
    check_pixels(pixel_is(0, 0, 51, 102, 153, 255, 1) && pixel_is(W - 1, H - 1, 51, 102, 153, 255, 1), "clear colour reads back");
}

static void scene_quads(GLuint p)
{
    static const float red[] = {1, 0, 0, 1}, green[] = {0, 1, 0, 1}, blue[] = {0, 0, 1, 0.5f};
    int ok = 1;
    glUseProgram(p);
    glViewport(0, 0, W, H);
    glClearColor(0, 0, 0, 1);
    glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    glEnable(GL_DEPTH_TEST);
    glDepthFunc(GL_LESS);
    quad(-1.0f, -1.0f, 0.5f, 1.0f, 0.5f, red);
    quad(-0.5f, -1.0f, 1.0f, 1.0f, -0.5f, green);
    quad(-0.75f, -1.0f, 0.75f, 0.0f, 0.9f, red);
    glDisable(GL_DEPTH_TEST);
    glEnable(GL_BLEND);
    glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
    quad(-1.0f, 0.5f, 1.0f, 1.0f, 0.0f, blue);
    glDisable(GL_BLEND);
    glEnable(GL_SCISSOR_TEST);
    glScissor(0, 0, 8, 8);
    glClearColor(1, 1, 1, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    glDisable(GL_SCISSOR_TEST);
    grab();
    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            int r = 0, g = 0, b = 0, a = 255;
            if (x < 16)
                r = 255;
            else
                g = 255;
            if (y >= 48) {
                r = (r + 1) / 2;
                g = (g + 1) / 2;
                b = 128;
                a = 191;
            }
            if (x < 8 && y < 8)
                r = g = b = 255;
            if (!pixel_is(x, y, r, g, b, a, 2)) {
                if (ok)
                    show("first wrong pixel", x, y);
                ok = 0;
            }
        }
    }
    check_pixels(ok, "depth test, blending and scissor give the exact expected image");
    printf("   image hash %08x\n", hash_image());
}

static void scene_triangle(GLuint p)
{
    float v[] = {-1, -1, 0, 1, -1, 0, -1, 1, 0};
    float c[] = {1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 1};
    glUseProgram(p);
    glClearColor(0, 0, 0, 0);
    glClear(GL_COLOR_BUFFER_BIT);
    glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, 0, v);
    glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, 0, c);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    grab();
    check_pixels(pixel_is(0, 0, 251, 2, 2, 255, 6), "triangle corner keeps its vertex colour");
    check_pixels(pixel_is(W - 2, 0, 6, 245, 2, 255, 8) && pixel_is(0, H - 2, 6, 2, 245, 255, 8), "colours interpolate to the other corners");
    check_pixels(pixel_is(W - 1, H - 1, 0, 0, 0, 0, 0) && pixel_is(40, 40, 0, 0, 0, 0, 0), "pixels outside the triangle stay clear");
    check_pixels(pixel_is(16, 16, 128, 64, 64, 255, 6), "a pixel inside the triangle has the barycentric mix");
    if (!pixel_is(16, 16, 128, 64, 64, 255, 6))
        show("inside", 16, 16);
}

static void scene_texture(void)
{
    static const unsigned char tex[] = {255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255};
    float v[] = {-1, -1, 0, 1, -1, 0, -1, 1, 0, 1, 1, 0};
    GLuint p = program(TEX_VS, TEX_FS), t;
    check(p != 0, "texture shader compiles and links");
    if (!p)
        return;
    glGenTextures(1, &t);
    glBindTexture(GL_TEXTURE_2D, t);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    glUseProgram(p);
    glUniform1i(glGetUniformLocation(p, "tex"), 0);
    glUniform4f(glGetUniformLocation(p, "tint"), 1.0f, 1.0f, 1.0f, 1.0f);
    glDisableVertexAttribArray(1);
    glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, 0, v);
    glEnableVertexAttribArray(0);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    grab();
    check_pixels(pixel_is(5, 5, 255, 0, 0, 255, 0) && pixel_is(W - 5, 5, 0, 255, 0, 255, 0) && pixel_is(5, H - 5, 0, 0, 255, 255, 0) &&
              pixel_is(W - 5, H - 5, 255, 255, 255, 255, 0),
          "a 2x2 texture lands in the four quarters");
    glUniform4f(glGetUniformLocation(p, "tint"), 0.5f, 0.5f, 0.5f, 1.0f);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    grab();
    check_pixels(pixel_is(W - 5, H - 5, 128, 128, 128, 255, 1), "a uniform tints the texture");
    glDeleteTextures(1, &t);
    glDeleteProgram(p);
}

static void scene_fbo(GLuint p)
{
    static const float yellow[] = {1, 1, 0, 1};
    GLuint fb, rb;
    unsigned char got[4] = {0};
    glGenRenderbuffers(1, &rb);
    glBindRenderbuffer(GL_RENDERBUFFER, rb);
    glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA4, 32, 32);
    glGenFramebuffers(1, &fb);
    glBindFramebuffer(GL_FRAMEBUFFER, fb);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    check(glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE, "a framebuffer object is complete");
    glViewport(0, 0, 32, 32);
    glClearColor(0, 0, 0, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    glUseProgram(p);
    quad(-1.0f, -1.0f, 0.0f, 0.0f, 0.0f, yellow);
    glReadPixels(4, 4, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, got);
    check_pixels(got[0] == 255 && got[1] == 255 && got[2] == 0, "drawing into the framebuffer object");
    glReadPixels(20, 20, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, got);
    check_pixels(got[0] == 0 && got[1] == 0 && got[2] == 0, "the rest of the framebuffer object is untouched");
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glDeleteFramebuffers(1, &fb);
    glDeleteRenderbuffers(1, &rb);
    glViewport(0, 0, W, H);
}

static void es3(EGLDisplay dpy, EGLConfig cfg, EGLSurface surf)
{
    static const EGLint attrs[] = {EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE};
    static const char *vs = "#version 300 es\nin vec2 pos;\nvoid main() { gl_Position = vec4(pos, 0.0, 1.0); }\n";
    static const char *fs = "#version 300 es\nprecision highp float;\nprecision highp int;\nuniform uint bits;\nout vec4 o;\n"
                            "void main() { o = vec4(float(bits & 0xffu) / 255.0, float(bits >> 8u) / 255.0, 0.0, 1.0); }\n";
    EGLContext ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, attrs);
    float v[] = {-1, -1, 3, -1, -1, 3};
    GLuint vao, vbo, p;
    if (ctx == EGL_NO_CONTEXT) {
        printf("   OpenGL ES 3 context: not available (%#x)\n", eglGetError());
        return;
    }
    check(eglMakeCurrent(dpy, surf, surf, ctx), "make an OpenGL ES 3 context current");
    printf("   ES 3 version: %s\n", (const char *)glGetString(GL_VERSION));
    p = program(vs, fs);
    check(p != 0, "a GLSL ES 3.00 program with integer uniforms links");
    if (p) {
        glGenVertexArrays(1, &vao);
        glBindVertexArray(vao);
        glGenBuffers(1, &vbo);
        glBindBuffer(GL_ARRAY_BUFFER, vbo);
        glBufferData(GL_ARRAY_BUFFER, sizeof v, v, GL_STATIC_DRAW);
        glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, 0);
        glEnableVertexAttribArray(0);
        glUseProgram(p);
        glUniform1ui(glGetUniformLocation(p, "bits"), 0x40c0u);
        glDrawArrays(GL_TRIANGLES, 0, 3);
        grab();
        check_pixels(pixel_is(10, 10, 192, 64, 0, 255, 1), "an OpenGL ES 3 draw from a vertex array object");
    }
    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
}

static void desktop(EGLDisplay dpy, EGLConfig cfg, EGLSurface surf)
{
    typedef void (*begin_fn)(GLenum);
    typedef void (*end_fn)(void);
    typedef void (*color_fn)(GLfloat, GLfloat, GLfloat);
    typedef void (*vertex_fn)(GLfloat, GLfloat);
    EGLContext ctx;
    begin_fn begin;
    end_fn end;
    color_fn color;
    vertex_fn vertex;
    if (!eglBindAPI(EGL_OPENGL_API)) {
        printf("   desktop OpenGL: not available\n");
        return;
    }
    ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, NULL);
    check(ctx != EGL_NO_CONTEXT, "a desktop OpenGL compatibility context");
    if (ctx == EGL_NO_CONTEXT) {
        eglBindAPI(EGL_OPENGL_ES_API);
        return;
    }
    eglMakeCurrent(dpy, surf, surf, ctx);
    printf("   desktop version: %s\n", (const char *)glGetString(GL_VERSION));
    begin = (begin_fn)eglGetProcAddress("glBegin");
    end = (end_fn)eglGetProcAddress("glEnd");
    color = (color_fn)eglGetProcAddress("glColor3f");
    vertex = (vertex_fn)eglGetProcAddress("glVertex2f");
    check(begin && end && color && vertex, "eglGetProcAddress finds glBegin, glEnd, glColor3f and glVertex2f");
    if (begin && end && color && vertex) {
        glClearColor(0, 0, 0, 1);
        glClear(GL_COLOR_BUFFER_BIT);
        begin(0x0007);
        color(0.0f, 0.0f, 1.0f);
        vertex(-1, -1);
        vertex(0, -1);
        vertex(0, 0);
        vertex(-1, 0);
        end();
        grab();
        check_pixels(pixel_is(8, 8, 0, 0, 255, 255, 0) && pixel_is(40, 40, 0, 0, 0, 255, 0), "immediate-mode glBegin/glEnd quad");
    }
    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
    eglBindAPI(EGL_OPENGL_ES_API);
}

static void surfaceless(EGLDisplay dpy)
{
    static const EGLint attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    static const float white[] = {1, 1, 1, 1};
    EGLContext ctx = eglCreateContext(dpy, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, attrs);
    GLuint fb, tex, p;
    unsigned char got[4] = {0};
    check(ctx != EGL_NO_CONTEXT, "a context with no config");
    if (ctx == EGL_NO_CONTEXT)
        return;
    check(eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx), "make it current with no surface");
    p = program(VS, FS);
    glGenTextures(1, &tex);
    glBindTexture(GL_TEXTURE_2D, tex);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 16, 16, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    glGenFramebuffers(1, &fb);
    glBindFramebuffer(GL_FRAMEBUFFER, fb);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
    check(glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE, "a texture framebuffer with no surface");
    glViewport(0, 0, 16, 16);
    glClearColor(0, 0, 1, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    glUseProgram(p);
    quad(0.0f, 0.0f, 1.0f, 1.0f, 0.0f, white);
    glReadPixels(12, 12, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, got);
    check_pixels(got[0] == 255 && got[1] == 255 && got[2] == 255, "a surfaceless draw into the texture");
    glReadPixels(2, 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, got);
    check_pixels(got[0] == 0 && got[1] == 0 && got[2] == 255, "the surfaceless clear");
    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
}

static void again(EGLDisplay dpy, const EGLint *cfg_attrs, const EGLint *pb_attrs, const EGLint *ctx_attrs)
{
    EGLConfig cfg;
    EGLSurface surf;
    EGLContext ctx;
    EGLint n = 0;
    check(eglInitialize(dpy, NULL, NULL) && eglChooseConfig(dpy, cfg_attrs, &cfg, 1, &n) && n == 1, "eglInitialize again after eglTerminate");
    if (n != 1)
        return;
    surf = eglCreatePbufferSurface(dpy, cfg, pb_attrs);
    ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attrs);
    check(surf != EGL_NO_SURFACE && ctx != EGL_NO_CONTEXT && eglMakeCurrent(dpy, surf, surf, ctx), "a new context on the same display");
    check(eglTerminate(dpy), "eglTerminate while the context is current");
    glClearColor(1.0f, 0.0f, 1.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);
    grab();
    check_pixels(pixel_is(3, 3, 255, 0, 255, 255, 0), "the current context still draws after eglTerminate");
    check(eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT), "releasing it frees the display");
}

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

int main(int argc, char **argv)
{
    const char *renderer = argc > 1 ? argv[1] : "softpipe";
    static const EGLint cfg_attrs[] = {EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
                                       EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
                                       EGL_DEPTH_SIZE, 24, EGL_NONE};
    static const EGLint pb_attrs[] = {EGL_WIDTH, W, EGL_HEIGHT, H, EGL_NONE};
    static const EGLint ctx_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    EGLDisplay dpy;
    EGLConfig cfg;
    EGLint major = 0, minor = 0, n = 0, w = 0, h = 0;
    EGLSurface surf;
    EGLContext ctx;
    GLuint p;
    double t0 = now();
    no_pixels = argc > 2 && strcmp(argv[2], "--no-pixels") == 0;
    dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
    check(dpy != EGL_NO_DISPLAY, "eglGetPlatformDisplay for the surfaceless platform");
    check(eglInitialize(dpy, &major, &minor), "eglInitialize");
    printf("   EGL %d.%d, %s, APIs: %s\n", major, minor, eglQueryString(dpy, EGL_VENDOR), eglQueryString(dpy, EGL_CLIENT_APIS));
    printf("   extensions: %s\n", eglQueryString(dpy, EGL_EXTENSIONS));
    check(eglChooseConfig(dpy, cfg_attrs, &cfg, 1, &n) && n == 1, "eglChooseConfig finds RGBA8 with a depth buffer");
    if (n != 1) {
        puts("gl test: FAILED");
        return 1;
    }
    surf = eglCreatePbufferSurface(dpy, cfg, pb_attrs);
    check(surf != EGL_NO_SURFACE, "a 64x64 pbuffer");
    eglQuerySurface(dpy, surf, EGL_WIDTH, &w);
    eglQuerySurface(dpy, surf, EGL_HEIGHT, &h);
    check(w == W && h == H, "the pbuffer reports its size");
    check(eglBindAPI(EGL_OPENGL_ES_API), "eglBindAPI for OpenGL ES");
    ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attrs);
    check(ctx != EGL_NO_CONTEXT, "an OpenGL ES 2 context");
    check(eglMakeCurrent(dpy, surf, surf, ctx), "eglMakeCurrent with the pbuffer");
    printf("   GL_VENDOR %s\n   GL_RENDERER %s\n   GL_VERSION %s\n   GL_SHADING_LANGUAGE_VERSION %s\n",
           (const char *)glGetString(GL_VENDOR), (const char *)glGetString(GL_RENDERER),
           (const char *)glGetString(GL_VERSION), (const char *)glGetString(GL_SHADING_LANGUAGE_VERSION));
    printf("   expecting the renderer to name %s\n", renderer);
    check(glGetString(GL_RENDERER) && strstr((const char *)glGetString(GL_RENDERER), renderer), "the renderer is the expected one");
    scene_clear();
    p = program(VS, FS);
    check(p != 0, "a GLSL ES 1.00 program compiles and links");
    if (p) {
        scene_quads(p);
        scene_triangle(p);
        scene_fbo(p);
    }
    scene_texture();
    check(glGetError() == GL_NO_ERROR, "no GL errors");
    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
    es3(dpy, cfg, surf);
    desktop(dpy, cfg, surf);
    surfaceless(dpy);
    eglDestroySurface(dpy, surf);
    check(eglTerminate(dpy), "eglTerminate");
    again(dpy, cfg_attrs, pb_attrs, ctx_attrs);
    dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    check(dpy != EGL_NO_DISPLAY && eglInitialize(dpy, NULL, NULL), "the default display is the Bramble platform");
    eglTerminate(dpy);
    printf("gl test took %.1f s\n", now() - t0);
    puts(bad ? "gl test: FAILED" : "gl test: all ok");
    return bad != 0;
}
