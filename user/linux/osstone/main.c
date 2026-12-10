#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/select.h>
#include <sys/soundcard.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SNDCTL_DSP_GETPLAYVOL
#define SNDCTL_DSP_GETPLAYVOL _IOR('P', 24, int)
#define SNDCTL_DSP_SETPLAYVOL _IOWR('P', 24, int)
#endif
#ifndef SNDCTL_DSP_HALT_OUTPUT
#define SNDCTL_DSP_HALT_OUTPUT _IO('P', 34)
#endif
#ifndef AFMT_S32_LE
#define AFMT_S32_LE 0x00001000
#endif
#ifndef SOUND_MIXER_READ_MUTE
#define SOUND_MIXER_READ_MUTE MIXER_READ(28)
#endif

#define SELF "/Applications/osstone.app"

extern char **environ;

static void fail(const char *what) {
    printf("osstone: FAIL %s (errno %d %s)\n", what, errno, strerror(errno));
    exit(1);
}

static int width(int fmt) {
    return fmt == AFMT_U8 ? 1 : fmt == AFMT_S32_LE ? 4 : 2;
}

static void put(unsigned char *p, int fmt, double v) {
    long s = lrint(v * 32767.0);
    if (fmt == AFMT_U8) {
        p[0] = (unsigned char)((s >> 8) + 128);
    } else if (fmt == AFMT_S16_BE) {
        p[0] = (unsigned char)(s >> 8);
        p[1] = (unsigned char)s;
    } else if (fmt == AFMT_S32_LE) {
        int32_t w = (int32_t)(s * 65536);
        memcpy(p, &w, 4);
    } else {
        int16_t w = (int16_t)s;
        memcpy(p, &w, 2);
    }
}

static unsigned char *tone(int rate, int ch, int fmt, double left, double right, double seconds, double amp, size_t *len) {
    size_t frames = (size_t)(rate * seconds);
    int w = width(fmt);
    unsigned char *buf = malloc(frames * ch * w);
    if (!buf) fail("malloc");
    for (size_t i = 0; i < frames; i++) {
        double t = (double)i / rate;
        double fade = fmin(1.0, fmin(t, seconds - t) / 0.005);
        for (int c = 0; c < ch; c++) {
            double f = c == 0 ? left : right;
            put(buf + (i * ch + c) * w, fmt, amp * fade * sin(2 * M_PI * f * t));
        }
    }
    *len = frames * ch * w;
    return buf;
}

static int set(int fd, unsigned long req, int want, const char *what) {
    int v = want;
    if (ioctl(fd, req, &v) < 0) fail(what);
    return v;
}

static int wait_ready(int fd, int how, int ep) {
    if (how == 0) {
        struct pollfd p = {fd, POLLOUT, 0};
        int n = poll(&p, 1, 2000);
        return n == 1 && (p.revents & POLLOUT);
    }
    if (how == 1) {
        fd_set w;
        FD_ZERO(&w);
        FD_SET(fd, &w);
        struct timeval tv = {2, 0};
        int n = select(fd + 1, NULL, &w, NULL, &tv);
        return n == 1 && FD_ISSET(fd, &w);
    }
    struct epoll_event e;
    int n = epoll_wait(ep, &e, 1, 2000);
    return n == 1 && (e.events & EPOLLOUT);
}

static int mixer(int argc, char **argv) {
    int fd = open("/dev/mixer", O_RDONLY);
    if (fd < 0) fail("open /dev/mixer");
    struct stat st;
    if (fstat(fd, &st) < 0 || !S_ISCHR(st.st_mode)) fail("/dev/mixer is a character device");
    int mask = 0;
    if (ioctl(fd, SOUND_MIXER_READ_DEVMASK, &mask) < 0 || (mask & (SOUND_MASK_VOLUME | SOUND_MASK_PCM)) != (SOUND_MASK_VOLUME | SOUND_MASK_PCM)) fail("devmask has volume and pcm");
    if (argc >= 2) {
        int level = atoi(argv[1]);
        unsigned long req = strcmp(argv[0], "pcm") == 0 ? SOUND_MIXER_WRITE_PCM : SOUND_MIXER_WRITE_VOLUME;
        int got = set(fd, req, level | level << 8, "mixer write");
        if ((got & 0xff) != level) fail("mixer write reads back what was set");
    }
    int vol = 0, pcm = 0, mute = 0, version = 0;
    if (ioctl(fd, SOUND_MIXER_READ_VOLUME, &vol) < 0) fail("read volume");
    if (ioctl(fd, SOUND_MIXER_READ_PCM, &pcm) < 0) fail("read pcm");
    if (ioctl(fd, SOUND_MIXER_READ_MUTE, &mute) < 0) fail("read mute");
    if (ioctl(fd, OSS_GETVERSION, &version) < 0) fail("version");
    mixer_info info;
    if (ioctl(fd, SOUND_MIXER_INFO, &info) < 0) fail("mixer info");
    printf("mixer: volume %d:%d pcm %d:%d mute %d, %s (%s), OSS %x\n", vol & 0xff, (vol >> 8) & 0xff, pcm & 0xff, (pcm >> 8) & 0xff, mute, info.name, info.id, version);
    close(fd);
    return 0;
}

static int two(char **argv) {
    pid_t pids[2];
    for (int i = 0; i < 2; i++) {
        pids[i] = fork();
        if (pids[i] < 0) fail("fork");
        if (pids[i] == 0) {
            char *args[] = {SELF, "-q", "-r", "48000", "-c", "2", argv[i], argv[2], NULL};
            execve(SELF, args, environ);
            _exit(127);
        }
    }
    int ok = 1;
    for (int i = 0; i < 2; i++) {
        int st = 0;
        if (waitpid(pids[i], &st, 0) != pids[i] || !WIFEXITED(st) || WEXITSTATUS(st) != 0) ok = 0;
    }
    if (!ok) fail("both players finished");
    printf("osstone: two players done\n");
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc >= 2 && strcmp(argv[1], "--mixer") == 0) return mixer(argc - 2, argv + 2);
    if (argc >= 5 && strcmp(argv[1], "--two") == 0) return two(argv + 2);
    int rate = 48000, ch = 1, fmt = AFMT_S16_LE, vol = -1, frag = 0, nonblock = 0, reset = 0, quiet = 0;
    double amp = 0.5;
    int i = 1;
    for (; i < argc && argv[i][0] == '-'; i++) {
        const char *a = argv[i];
        if (!strcmp(a, "-n")) nonblock = 1;
        else if (!strcmp(a, "-R")) reset = 1;
        else if (!strcmp(a, "-q")) quiet = 1;
        else if (i + 1 < argc && !strcmp(a, "-r")) rate = atoi(argv[++i]);
        else if (i + 1 < argc && !strcmp(a, "-c")) ch = atoi(argv[++i]);
        else if (i + 1 < argc && !strcmp(a, "-v")) vol = atoi(argv[++i]);
        else if (i + 1 < argc && !strcmp(a, "-F")) frag = (int)strtol(argv[++i], NULL, 0);
        else if (i + 1 < argc && !strcmp(a, "-f")) {
            const char *f = argv[++i];
            fmt = !strcmp(f, "u8") ? AFMT_U8 : !strcmp(f, "s16be") ? AFMT_S16_BE : !strcmp(f, "s32") ? AFMT_S32_LE : AFMT_S16_LE;
        } else break;
    }
    if (argc - i != 2) {
        fprintf(stderr, "usage: osstone [-r rate] [-c channels] [-f u8|s16|s16be|s32] [-v volume] [-F fragments] [-n] [-R] LEFT[:RIGHT] SECONDS\n       osstone --mixer [volume|pcm LEVEL]\n       osstone --two LEFT[:RIGHT] LEFT[:RIGHT] SECONDS\n");
        return 2;
    }
    double left = atof(argv[i]), right = left, seconds = atof(argv[i + 1]);
    const char *colon = strchr(argv[i], ':');
    if (colon) right = atof(colon + 1);

    int fd = open("/dev/dsp", O_WRONLY | (nonblock ? O_NONBLOCK : 0));
    if (fd < 0) fail("open /dev/dsp");
    if (frag) set(fd, SNDCTL_DSP_SETFRAGMENT, frag, "setfragment");
    if (set(fd, SNDCTL_DSP_SETFMT, fmt, "setfmt") != fmt) fail("format accepted");
    if (set(fd, SNDCTL_DSP_CHANNELS, ch, "channels") != ch) fail("channels accepted");
    if (set(fd, SNDCTL_DSP_SPEED, rate, "speed") != rate) fail("rate accepted");
    if (vol >= 0) {
        set(fd, SNDCTL_DSP_SETPLAYVOL, vol | vol << 8, "setplayvol");
        if ((set(fd, SNDCTL_DSP_GETPLAYVOL, 0, "getplayvol") & 0xff) != vol) fail("play volume reads back");
    }
    audio_buf_info space;
    if (ioctl(fd, SNDCTL_DSP_GETOSPACE, &space) < 0) fail("getospace");
    if (space.fragstotal < 2 || space.fragsize <= 0 || space.bytes < space.fragsize) fail("buffer geometry");
    int blk = set(fd, SNDCTL_DSP_GETBLKSIZE, 0, "getblksize");
    if (blk != space.fragsize) fail("block size is the fragment size");
    if (!quiet) printf("osstone: %d Hz, %d ch, format %#x, %d fragments of %d bytes, %d free\n", rate, ch, fmt, space.fragstotal, space.fragsize, space.bytes);

    if (reset) {
        int fl = fcntl(fd, F_GETFL);
        fcntl(fd, F_SETFL, fl | O_NONBLOCK);
        size_t blen;
        unsigned char *b = tone(rate, ch, fmt, 1500, 1500, 1.0, amp, &blen);
        ssize_t n = write(fd, b, blen), more = 0;
        if (n <= 0) fail("nonblocking write before reset");
        for (int k = 0; k < 100 && (more = write(fd, b + n, blen - n)) > 0; k++) n += more;
        if (more >= 0 || errno != EAGAIN) fail("a full buffer says EAGAIN");
        int delay = set(fd, SNDCTL_DSP_GETODELAY, 0, "odelay before reset");
        if (ioctl(fd, SNDCTL_DSP_RESET, 0) < 0) fail("reset");
        int after = set(fd, SNDCTL_DSP_GETODELAY, 0, "odelay after reset");
        if (delay <= 0 || after != 0) fail("reset empties the buffer");
        fcntl(fd, F_SETFL, fl);
        if (set(fd, SNDCTL_DSP_SETFMT, AFMT_QUERY, "format after reset") != fmt) fail("format kept over reset");
        printf("osstone: reset dropped %d of %zd bytes\n", delay, n);
        free(b);
    }

    size_t len;
    unsigned char *buf = tone(rate, ch, fmt, left, right, seconds, amp, &len);
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLOUT, .data.fd = fd};
    if (ep < 0 || epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev) < 0) fail("epoll");
    int waits[3] = {0, 0, 0}, again = 0, turn = 0;
    size_t at = 0;
    while (at < len) {
        size_t chunk = len - at < 4096 ? len - at : 4096;
        ssize_t n = write(fd, buf + at, nonblock ? len - at : chunk);
        if (n < 0 && errno == EAGAIN && nonblock) {
            again++;
            if (!wait_ready(fd, turn, ep)) fail(turn == 0 ? "poll" : turn == 1 ? "select" : "epoll");
            waits[turn]++;
            turn = (turn + 1) % 3;
            continue;
        }
        if (n < 0) fail("write");
        if (!nonblock && (size_t)n != chunk) fail("a blocking write takes everything");
        at += n;
    }
    int delay = set(fd, SNDCTL_DSP_GETODELAY, 0, "odelay");
    if (ioctl(fd, SNDCTL_DSP_POST, 0) < 0) fail("post");
    if (nonblock) fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) & ~O_NONBLOCK);
    if (ioctl(fd, SNDCTL_DSP_SYNC, 0) < 0) fail("sync");
    int after = set(fd, SNDCTL_DSP_GETODELAY, 0, "odelay after sync");
    count_info ci;
    if (ioctl(fd, SNDCTL_DSP_GETOPTR, &ci) < 0) fail("getoptr");
    if (after != 0 || ci.bytes != (int)len) fail("sync plays everything");
    if (nonblock) {
        if (again == 0 || waits[0] == 0 || waits[1] == 0 || waits[2] == 0) fail("nonblocking writes waited with poll, select and epoll");
        printf("osstone: %d EAGAIN, woken by poll %d, select %d, epoll %d times\n", again, waits[0], waits[1], waits[2]);
    }
    if (!quiet) printf("osstone: %.0f Hz", left);
    if (!quiet && right != left) printf(" + %.0f Hz", right);
    if (!quiet) printf(" for %g s, %zu bytes, delay %d before sync\n", seconds, len, delay);
    close(ep);
    close(fd);
    free(buf);
    printf("osstone: done\n");
    return 0;
}
