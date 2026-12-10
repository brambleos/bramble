#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <EGL/egl.h>
#include <EGL/eglbramble.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>

#include "../../include/bramble.h"

#define PI 3.14159265358979f

struct gear {
    GLuint vbo;
    int count;
    float color[4];
    float x, y;
};

struct glyph {
    char c;
    unsigned char rows[7];
};

static const struct glyph FONT[] = {
    {'0', {0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E}}, {'1', {0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E}},
    {'2', {0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F}}, {'3', {0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E}},
    {'4', {0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02}}, {'5', {0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E}},
    {'6', {0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E}}, {'7', {0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08}},
    {'8', {0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E}}, {'9', {0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C}},
    {'.', {0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C}}, {'x', {0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11}},
    {'f', {0x06, 0x09, 0x08, 0x1C, 0x08, 0x08, 0x08}}, {'p', {0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10}},
    {'s', {0x00, 0x00, 0x0E, 0x10, 0x0E, 0x01, 0x1E}}, {'r', {0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10}},
    {'a', {0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F}}, {'m', {0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11}},
    {'e', {0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E}},
};

static const char *GEAR_VS =
    "attribute vec3 pos;\n"
    "attribute vec3 normal;\n"
    "uniform mat4 mvp;\n"
    "uniform mat4 mv;\n"
    "uniform vec4 color;\n"
    "varying vec4 shade;\n"
    "void main() {\n"
    "    vec3 n = normalize((mv * vec4(normal, 0.0)).xyz);\n"
    "    float d = max(dot(n, normalize(vec3(5.0, 5.0, 10.0))), 0.0);\n"
    "    shade = vec4(color.rgb * (0.25 + 0.75 * d), 1.0);\n"
    "    gl_Position = mvp * vec4(pos, 1.0);\n"
    "}\n";

static const char *GEAR_FS =
    "precision mediump float;\n"
    "varying vec4 shade;\n"
    "void main() { gl_FragColor = shade; }\n";

static const char *TEXT_VS =
    "attribute vec2 pos;\n"
    "uniform vec2 size;\n"
    "void main() { gl_Position = vec4(pos.x / size.x * 2.0 - 1.0, 1.0 - pos.y / size.y * 2.0, 0.0, 1.0); }\n";

static const char *TEXT_FS =
    "precision mediump float;\n"
    "uniform vec4 color;\n"
    "void main() { gl_FragColor = color; }\n";

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void mat_mul(float *out, const float *a, const float *b)
{
    float r[16];
    for (int c = 0; c < 4; c++)
        for (int row = 0; row < 4; row++)
            r[c * 4 + row] = a[row] * b[c * 4] + a[4 + row] * b[c * 4 + 1] + a[8 + row] * b[c * 4 + 2] + a[12 + row] * b[c * 4 + 3];
    memcpy(out, r, sizeof r);
}

static void mat_identity(float *m)
{
    memset(m, 0, 16 * sizeof(float));
    m[0] = m[5] = m[10] = m[15] = 1.0f;
}

static void mat_translate(float *m, float x, float y, float z)
{
    float t[16];
    mat_identity(t);
    t[12] = x;
    t[13] = y;
    t[14] = z;
    mat_mul(m, m, t);
}

static void mat_rotate(float *m, float degrees, float x, float y, float z)
{
    float r[16], a = degrees * PI / 180.0f, c = cosf(a), s = sinf(a), k = 1.0f - c;
    mat_identity(r);
    r[0] = x * x * k + c;
    r[1] = y * x * k + z * s;
    r[2] = x * z * k - y * s;
    r[4] = x * y * k - z * s;
    r[5] = y * y * k + c;
    r[6] = y * z * k + x * s;
    r[8] = x * z * k + y * s;
    r[9] = y * z * k - x * s;
    r[10] = z * z * k + c;
    mat_mul(m, m, r);
}

static void mat_frustum(float *m, float l, float r, float b, float t, float n, float f)
{
    memset(m, 0, 16 * sizeof(float));
    m[0] = 2 * n / (r - l);
    m[5] = 2 * n / (t - b);
    m[8] = (r + l) / (r - l);
    m[9] = (t + b) / (t - b);
    m[10] = -(f + n) / (f - n);
    m[11] = -1;
    m[14] = -2 * f * n / (f - n);
}

static float *put_vertex(float *v, float r, float a, float z, float nx, float ny, float nz)
{
    v[0] = r * cosf(a);
    v[1] = r * sinf(a);
    v[2] = z;
    v[3] = nx;
    v[4] = ny;
    v[5] = nz;
    return v + 6;
}

static float *put_quad(float *v, const float p[4][3], float nx, float ny, float nz)
{
    static const int order[6] = {0, 1, 2, 0, 2, 3};
    for (int i = 0; i < 6; i++) {
        memcpy(v, p[order[i]], 3 * sizeof(float));
        v[3] = nx;
        v[4] = ny;
        v[5] = nz;
        v += 6;
    }
    return v;
}

static float *put_face(float *v, float r0, float a0, float r1, float a1, float r2, float a2, float r3, float a3, float z, float nz)
{
    v = put_vertex(v, r0, a0, z, 0, 0, nz);
    v = put_vertex(v, r1, a1, z, 0, 0, nz);
    v = put_vertex(v, r2, a2, z, 0, 0, nz);
    v = put_vertex(v, r0, a0, z, 0, 0, nz);
    v = put_vertex(v, r2, a2, z, 0, 0, nz);
    v = put_vertex(v, r3, a3, z, 0, 0, nz);
    return v;
}

static float *put_side(float *v, float ra, float aa, float rb, float ab, float w, int inward)
{
    float xa = ra * cosf(aa), ya = ra * sinf(aa), xb = rb * cosf(ab), yb = rb * sinf(ab);
    float nx = yb - ya, ny = xa - xb, len = sqrtf(nx * nx + ny * ny);
    float p[4][3] = {{xa, ya, w}, {xb, yb, w}, {xb, yb, -w}, {xa, ya, -w}};
    if (len > 0) {
        nx /= len;
        ny /= len;
    }
    if (inward) {
        nx = -nx;
        ny = -ny;
    }
    return put_quad(v, p, nx, ny, 0);
}

static void make_gear(struct gear *g, float inner, float outer, float width, int teeth, float depth)
{
    float r0 = inner, r1 = outer - depth / 2, r2 = outer + depth / 2, w = width / 2;
    float da = 2 * PI / teeth / 4;
    int quads = teeth * 9;
    float *data = malloc((size_t)quads * 6 * 6 * sizeof(float)), *v = data;
    for (int i = 0; i < teeth; i++) {
        float a = i * 2 * PI / teeth;
        for (int side = 0; side < 2; side++) {
            float z = side ? -w : w, nz = side ? -1.0f : 1.0f;
            v = put_face(v, r0, a, r1, a, r1, a + 4 * da, r0, a + 4 * da, z, nz);
            v = put_face(v, r1, a, r2, a + da, r2, a + 2 * da, r1, a + 3 * da, z, nz);
        }
        v = put_side(v, r1, a, r2, a + da, w, 0);
        v = put_side(v, r2, a + da, r2, a + 2 * da, w, 0);
        v = put_side(v, r2, a + 2 * da, r1, a + 3 * da, w, 0);
        v = put_side(v, r1, a + 3 * da, r1, a + 4 * da, w, 0);
        v = put_side(v, r0, a + 4 * da, r0, a, w, 1);
    }
    g->count = (int)((v - data) / 6);
    glGenBuffers(1, &g->vbo);
    glBindBuffer(GL_ARRAY_BUFFER, g->vbo);
    glBufferData(GL_ARRAY_BUFFER, (GLsizeiptr)((v - data) * sizeof(float)), data, GL_STATIC_DRAW);
    free(data);
}

static GLuint compile(GLenum kind, const char *src)
{
    GLuint s = glCreateShader(kind);
    GLint ok = 0;
    glShaderSource(s, 1, &src, NULL);
    glCompileShader(s);
    glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[512];
        glGetShaderInfoLog(s, sizeof log, NULL, log);
        fprintf(stderr, "gears: shader: %s\n", log);
        exit(1);
    }
    return s;
}

static GLuint link_program(const char *vs, const char *fs, const char *a0, const char *a1)
{
    GLuint p = glCreateProgram();
    GLint ok = 0;
    glAttachShader(p, compile(GL_VERTEX_SHADER, vs));
    glAttachShader(p, compile(GL_FRAGMENT_SHADER, fs));
    glBindAttribLocation(p, 0, a0);
    if (a1)
        glBindAttribLocation(p, 1, a1);
    glLinkProgram(p);
    glGetProgramiv(p, GL_LINK_STATUS, &ok);
    if (!ok) {
        fprintf(stderr, "gears: the shaders did not link\n");
        exit(1);
    }
    return p;
}

static const unsigned char *glyph_rows(char c)
{
    for (unsigned i = 0; i < sizeof FONT / sizeof FONT[0]; i++)
        if (FONT[i].c == c)
            return FONT[i].rows;
    return NULL;
}

static int text_quads(float *v, const char *text, float x, float y, float s)
{
    int n = 0;
    for (; *text; text++, x += 6 * s) {
        const unsigned char *rows = glyph_rows(*text);
        if (!rows)
            continue;
        for (int r = 0; r < 7; r++) {
            for (int c = 0; c < 5; c++) {
                if (!(rows[r] & (0x10 >> c)))
                    continue;
                float x0 = x + c * s, y0 = y + r * s, x1 = x0 + s, y1 = y0 + s;
                float q[12] = {x0, y0, x1, y0, x1, y1, x0, y0, x1, y1, x0, y1};
                memcpy(v + n * 12, q, sizeof q);
                n++;
            }
        }
    }
    return n * 6;
}

struct scene {
    struct gear gears[3];
    GLuint gear_prog, text_prog;
    GLint mvp, mv, color, text_size, text_color;
    int width, height;
};

static void scene_init(struct scene *sc)
{
    static const float red[4] = {0.8f, 0.1f, 0.0f, 1.0f}, green[4] = {0.0f, 0.8f, 0.2f, 1.0f}, blue[4] = {0.2f, 0.2f, 1.0f, 1.0f};
    sc->gear_prog = link_program(GEAR_VS, GEAR_FS, "pos", "normal");
    sc->mvp = glGetUniformLocation(sc->gear_prog, "mvp");
    sc->mv = glGetUniformLocation(sc->gear_prog, "mv");
    sc->color = glGetUniformLocation(sc->gear_prog, "color");
    sc->text_prog = link_program(TEXT_VS, TEXT_FS, "pos", NULL);
    sc->text_size = glGetUniformLocation(sc->text_prog, "size");
    sc->text_color = glGetUniformLocation(sc->text_prog, "color");
    make_gear(&sc->gears[0], 1.0f, 4.0f, 1.0f, 20, 0.7f);
    make_gear(&sc->gears[1], 0.5f, 2.0f, 2.0f, 10, 0.7f);
    make_gear(&sc->gears[2], 1.3f, 2.0f, 0.5f, 10, 0.7f);
    memcpy(sc->gears[0].color, red, sizeof red);
    memcpy(sc->gears[1].color, green, sizeof green);
    memcpy(sc->gears[2].color, blue, sizeof blue);
    sc->gears[0].x = -3.0f;
    sc->gears[0].y = -2.0f;
    sc->gears[1].x = 3.1f;
    sc->gears[1].y = -2.0f;
    sc->gears[2].x = -3.1f;
    sc->gears[2].y = 4.2f;
    glEnable(GL_DEPTH_TEST);
    glClearColor(0.05f, 0.06f, 0.09f, 1.0f);
}

static void scene_draw(struct scene *sc, float angle, const char *line1, const char *line2)
{
    static float text[2 * 32 * 35 * 12];
    float proj[16], view[16], aspect = (float)sc->height / (float)sc->width;
    float spins[3] = {angle, -2.0f * angle - 9.0f, -2.0f * angle - 25.0f};
    int n;
    glViewport(0, 0, sc->width, sc->height);
    glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    glEnable(GL_DEPTH_TEST);
    glUseProgram(sc->gear_prog);
    mat_frustum(proj, -1.0f, 1.0f, -aspect, aspect, 5.0f, 60.0f);
    mat_identity(view);
    mat_translate(view, 0.0f, 0.0f, -48.0f);
    mat_rotate(view, 20.0f, 1.0f, 0.0f, 0.0f);
    mat_rotate(view, 30.0f + angle * 0.1f, 0.0f, 1.0f, 0.0f);
    glEnableVertexAttribArray(0);
    glEnableVertexAttribArray(1);
    for (int i = 0; i < 3; i++) {
        float mv[16], mvp[16];
        memcpy(mv, view, sizeof mv);
        mat_translate(mv, sc->gears[i].x, sc->gears[i].y, 0.0f);
        mat_rotate(mv, spins[i], 0.0f, 0.0f, 1.0f);
        mat_mul(mvp, proj, mv);
        glUniformMatrix4fv(sc->mvp, 1, GL_FALSE, mvp);
        glUniformMatrix4fv(sc->mv, 1, GL_FALSE, mv);
        glUniform4fv(sc->color, 1, sc->gears[i].color);
        glBindBuffer(GL_ARRAY_BUFFER, sc->gears[i].vbo);
        glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, 6 * sizeof(float), (void *)0);
        glVertexAttribPointer(1, 3, GL_FLOAT, GL_FALSE, 6 * sizeof(float), (void *)(3 * sizeof(float)));
        glDrawArrays(GL_TRIANGLES, 0, sc->gears[i].count);
    }
    glDisableVertexAttribArray(1);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
    glDisable(GL_DEPTH_TEST);
    glUseProgram(sc->text_prog);
    glUniform2f(sc->text_size, (float)sc->width, (float)sc->height);
    {
        size_t len = strlen(line1) > strlen(line2) ? strlen(line1) : strlen(line2);
        float right = 24.0f + (float)len * 12.0f;
        float box[12] = {8, 8, right, 8, right, 52, 8, 8, right, 52, 8, 52};
        glUniform4f(sc->text_color, 0.0f, 0.0f, 0.0f, 1.0f);
        glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, box);
        glDrawArrays(GL_TRIANGLES, 0, 6);
    }
    n = text_quads(text, line1, 16, 14, 2.0f);
    n += text_quads(text + n * 2, line2, 16, 32, 2.0f);
    glUniform4f(sc->text_color, 1.0f, 1.0f, 1.0f, 1.0f);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, text);
    glDrawArrays(GL_TRIANGLES, 0, n);
}

static EGLConfig pick_config(EGLDisplay dpy, EGLint surface)
{
    EGLint attrs[] = {EGL_SURFACE_TYPE, surface, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8,
                      EGL_BLUE_SIZE, 8, EGL_DEPTH_SIZE, 16, EGL_NONE};
    EGLConfig cfg = NULL;
    EGLint n = 0;
    if (!eglChooseConfig(dpy, attrs, &cfg, 1, &n) || n != 1) {
        fprintf(stderr, "gears: no EGL config\n");
        exit(1);
    }
    return cfg;
}

static int offscreen(int width, int height, int frames, unsigned char *pixels, char *renderer, size_t renderer_size)
{
    static const EGLint ctx_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    EGLint pb[] = {EGL_WIDTH, width, EGL_HEIGHT, height, EGL_NONE};
    EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
    EGLConfig cfg;
    EGLSurface surf;
    EGLContext ctx;
    struct scene sc;
    char line1[32], line2[32];
    double t0, t;
    if (!eglInitialize(dpy, NULL, NULL))
        return 1;
    cfg = pick_config(dpy, EGL_PBUFFER_BIT);
    surf = eglCreatePbufferSurface(dpy, cfg, pb);
    ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attrs);
    if (surf == EGL_NO_SURFACE || ctx == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, surf, surf, ctx))
        return 1;
    memset(&sc, 0, sizeof sc);
    sc.width = width;
    sc.height = height;
    scene_init(&sc);
    snprintf(renderer, renderer_size, "%s", (const char *)glGetString(GL_RENDERER));
    if (!pixels)
        printf("gears: %s, %dx%d offscreen\n", renderer, width, height);
    t0 = now();
    for (int i = 0; i < frames; i++) {
        snprintf(line1, sizeof line1, "%d", i);
        snprintf(line2, sizeof line2, "%dx%d", width, height);
        scene_draw(&sc, i * 2.0f, line1, line2);
        eglSwapBuffers(dpy, surf);
    }
    glFinish();
    t = now() - t0;
    if (pixels)
        glReadPixels(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    else
        printf("gears: %d frames in %.2f s, %.1f fps\n", frames, t, frames / t);
    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
    eglDestroySurface(dpy, surf);
    eglTerminate(dpy);
    return 0;
}

static int bench(int width, int height, int frames)
{
    char renderer[64];
    return offscreen(width, height, frames, NULL, renderer, sizeof renderer);
}

static void write_ppm(const char *path, const unsigned char *pixels, int width, int height)
{
    FILE *f = fopen(path, "wb");
    if (!f) {
        fprintf(stderr, "gears: cannot write %s\n", path);
        return;
    }
    fprintf(f, "P6\n%d %d\n255\n", width, height);
    for (int y = height - 1; y >= 0; y--)
        for (int x = 0; x < width; x++)
            fwrite(pixels + ((size_t)y * width + x) * 4, 1, 3, f);
    fclose(f);
}

static int compare(int width, int height, const char *prefix)
{
    size_t size = (size_t)width * height * 4;
    unsigned char *gpu = malloc(size), *soft = malloc(size);
    char gpu_name[64], soft_name[64];
    long differ = 0;
    int worst = 0;
    if (!gpu || !soft || offscreen(width, height, 1, gpu, gpu_name, sizeof gpu_name))
        return 1;
    setenv("BRAMBLE_GL_DRIVER", "softpipe", 1);
    if (offscreen(width, height, 1, soft, soft_name, sizeof soft_name))
        return 1;
    for (size_t i = 0; i < size; i += 4) {
        int d = 0;
        for (int c = 0; c < 3; c++) {
            int e = abs(gpu[i + c] - soft[i + c]);
            d = e > d ? e : d;
        }
        worst = d > worst ? d : worst;
        differ += d > 8;
    }
    printf("gears: %s against %s at %dx%d: %ld of %d pixels differ by more than 8, largest difference %d\n", gpu_name, soft_name,
           width, height, differ, width * height, worst);
    if (prefix) {
        char path[256];
        snprintf(path, sizeof path, "%s-gpu.ppm", prefix);
        write_ppm(path, gpu, width, height);
        snprintf(path, sizeof path, "%s-softpipe.ppm", prefix);
        write_ppm(path, soft, width, height);
    }
    free(gpu);
    free(soft);
    if (differ * 100 > (long)width * height) {
        printf("gears: the frames differ\n");
        return 2;
    }
    printf("gears: the frames match\n");
    return 0;
}

int main(int argc, char **argv)
{
    static const EGLint ctx_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    struct bramble_egl_window win = {0, 640, 480};
    struct bw_event e;
    struct scene sc;
    EGLDisplay dpy;
    EGLConfig cfg;
    EGLSurface surf;
    EGLContext ctx;
    char line1[32] = "", line2[32] = "";
    double start, last;
    long frames = 0, last_frames = 0;
    int running = 1;
    if (argc >= 2 && strcmp(argv[1], "--bench") == 0)
        return bench(argc > 2 ? atoi(argv[2]) : 640, argc > 3 ? atoi(argv[3]) : 480, argc > 4 ? atoi(argv[4]) : 30);
    if (argc >= 2 && strcmp(argv[1], "--compare") == 0)
        return compare(argc > 2 ? atoi(argv[2]) : 640, argc > 3 ? atoi(argv[3]) : 480, argc > 4 ? argv[4] : NULL);
    win.id = bw_open("Gears", win.width, win.height);
    if (win.id < 0) {
        fprintf(stderr, "gears: no window (%d)\n", win.id);
        return 1;
    }
    while (bw_next(&e, 0))
        if (e.kind == BW_RESIZE && e.a > 0 && e.b > 0) {
            win.width = (int)e.a;
            win.height = (int)e.b;
        }
    dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    if (!eglInitialize(dpy, NULL, NULL)) {
        fprintf(stderr, "gears: eglInitialize failed\n");
        return 1;
    }
    cfg = pick_config(dpy, EGL_WINDOW_BIT);
    surf = eglCreateWindowSurface(dpy, cfg, (EGLNativeWindowType)&win, NULL);
    ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attrs);
    if (surf == EGL_NO_SURFACE || ctx == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, surf, surf, ctx)) {
        fprintf(stderr, "gears: EGL set-up failed (%#x)\n", eglGetError());
        return 1;
    }
    eglSwapInterval(dpy, 0);
    memset(&sc, 0, sizeof sc);
    scene_init(&sc);
    printf("gears: %s, %s\n", (const char *)glGetString(GL_RENDERER), (const char *)glGetString(GL_VERSION));
    start = last = now();
    snprintf(line1, sizeof line1, "fps");
    snprintf(line2, sizeof line2, "%dx%d", win.width, win.height);
    while (running) {
        double t;
        while (bw_next(&e, 0)) {
            if (e.kind == BW_CLOSE || (e.kind == BW_KEY && e.a == BW_KEY_ESC))
                running = 0;
            else if (e.kind == BW_RESIZE && e.a > 0 && e.b > 0) {
                win.width = (int)e.a;
                win.height = (int)e.b;
            }
        }
        if (!running)
            break;
        sc.width = win.width;
        sc.height = win.height;
        t = now();
        scene_draw(&sc, (float)((t - start) * 70.0), line1, line2);
        eglSwapBuffers(dpy, surf);
        frames++;
        t = now();
        if (t - last >= 2.0) {
            double fps = (frames - last_frames) / (t - last);
            snprintf(line1, sizeof line1, "%.1f fps", fps);
            snprintf(line2, sizeof line2, "%dx%d frame %ld", win.width, win.height, frames);
            printf("gears: %.1f fps at %dx%d\n", fps, win.width, win.height);
            fflush(stdout);
            last = t;
            last_frames = frames;
        }
    }
    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
    eglDestroySurface(dpy, surf);
    eglTerminate(dpy);
    bw_close(win.id);
    return 0;
}
