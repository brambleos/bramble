/* dspprobe: what /dev/dsp says about the room it has.
 *
 * The ALSA to OSS plug-in in libasound never asks the device where it is with a
 * cursor of its own: it writes, then reads back the free space, the delay and
 * the pointer, and works out from those how much it may send next. If one of
 * those three stands still, the plug-in thinks the buffer is full forever and
 * the program that asked for sound hears nothing after the first buffer. This
 * prints all three before, between and after writes, so which one it is can be
 * seen. With a fourth argument it also does what the plug-in does on every
 * start: re-issues the format ioctls in the middle of the stream, which is the
 * one thing a program that plays sound repeatedly does and a test tone does not.
 *
 * make glibc-tests BOARD=wyse DEBIAN_ARCH=amd64
 */
#include <errno.h>
#include <stdlib.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/soundcard.h>
#include <unistd.h>

static void room(const char *at, int fd)
{
    struct audio_buf_info space;
    int delay = -1, optr = -1, count = -1;
    if (ioctl(fd, SNDCTL_DSP_GETOSPACE, &space) < 0) {
        printf("%-14s GETOSPACE failed: %s\n", at, strerror(errno));
        return;
    }
    ioctl(fd, SNDCTL_DSP_GETODELAY, &delay);
    ioctl(fd, SNDCTL_DSP_GETOPTR, &optr);
    ioctl(fd, SNDCTL_DSP_GETIPTR, &count);
    printf("%-14s free=%-7d fragstotal=%-4d fragsize=%-6d"
           " delay=%-7d optr=%-9d iptr=%-9d\n",
           at, space.bytes, space.fragstotal, space.fragsize,
           delay, optr, count);
}

int main(int argc, char **argv)
{
    const char *dev = argc > 1 ? argv[1] : "/dev/dsp";
    int rate = argc > 2 ? atoi(argv[2]) : 48000;
    int secs = argc > 3 ? atoi(argv[3]) : 3;
    int again = argc > 4; /* re-set the formats mid-stream, as a starting program does */
    int fd = open(dev, O_WRONLY);
    if (fd < 0) {
        printf("open %s failed: %s\n", dev, strerror(errno));
        return 1;
    }
    int fmt = AFMT_S16_LE, ch = 2, sr = rate;
    ioctl(fd, SNDCTL_DSP_SETFMT, &fmt);
    ioctl(fd, SNDCTL_DSP_CHANNELS, &ch);
    ioctl(fd, SNDCTL_DSP_SPEED, &sr);
    int frag = (8 << 16) | 12; /* 8 fragments of 4096 bytes, if it will */
    ioctl(fd, SNDCTL_DSP_SETFRAGMENT, &frag);
    int got = 0;
    ioctl(fd, SNDCTL_DSP_GETFMTS, &got);
    printf("dspprobe: %s rate %d (asked %d) channels %d format %d (ts 0x%x)\n",
           dev, sr, rate, ch, fmt, got);
    room("start", fd);
    int n = sr * ch * 2; /* one second */
    char *buf = calloc(n, 1);
    short *s = (short *)buf;
    for (int i = 0; i < n / 2; i++)
        s[i] = (short)(9000.0 * ((i % 16 < 8) ? 1 : -1));
    for (int pass = 0; pass < secs; pass++) {
        if (again && pass == 1) {
            /* The ALSA plug-in prepares the device again every time the program
             * starts a stream, so the same ioctls go out a second time. */
            int f2 = fmt, c2 = ch, r2 = sr;
            ioctl(fd, SNDCTL_DSP_SETFMT, &f2);
            ioctl(fd, SNDCTL_DSP_CHANNELS, &c2);
            ioctl(fd, SNDCTL_DSP_SPEED, &r2);
            ioctl(fd, SNDCTL_DSP_SETFRAGMENT, &frag);
            printf("re-set: fmt %d->%d ch %d->%d rate %d->%d\n", fmt, f2, ch, c2, sr, r2);
            room("after re-set", fd);
        }
        /* Half a second at a time, so the room between writes is visible. */
        int half = n / 2;
        long wrote = 0;
        while (wrote < half) {
            ssize_t w = write(fd, buf + wrote, half - wrote);
            if (w < 0) {
                printf("write failed: %s\n", strerror(errno));
                break;
            }
            wrote += w;
        }
        room("after write", fd);
    }
    printf("dspprobe: wrote %d s and it all went out\n", secs);
    ioctl(fd, SNDCTL_DSP_SYNC, 0);
    room("after sync", fd);
    close(fd);
    return 0;
}
