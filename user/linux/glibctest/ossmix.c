/* ossmix - read or set the levels on Bramble's /dev/mixer, for testing.
 *
 * The numbers are written out because the two ways of numbering mixer devices
 * disagree: /usr/include/linux/soundcard.h in the Debian tree asks for a device
 * by index (SOUND_MIXER_READ_DEVMASK is 25 there), while the ioctls Bramble
 * answers are the Open Sound System 4 numbering, where the device mask is 254.
 * So this program uses the numbers the kernel actually implements, from
 * src/shell/oss.rs: read 0x80044d00 | device, write 0xc0044d00 | device, the
 * mask at 0x80044d00 | 254, and mute at device 28.
 *
 * ossmix read                 levels, mute, and the mask
 * ossmix vol 50                set the same level on both channels
 * ossmix vol 50:40             left:right
 * ossmix mute 1 | ossmix mute 0
 *
 * "vol" also accepts the older spelling "volume". Run 13 of the Firefox sound
 * job asked for "vol 40" and was refused by an argument check that wanted four
 * arguments for three, so that run has no volume line of its own; run 4, with
 * the older build of this program, has the measurement.
 *
 * make glibc-tests BOARD=wyse DEBIAN_ARCH=amd64
 */
#include <stdio.h>
#include <stdlib.h>
#include <fcntl.h>
#include <string.h>
#include <unistd.h>
#include <sys/ioctl.h>

#define MIX_READ 0x80044d00u
#define MIX_WRITE 0xc0044d00u
#define DEV_VOLUME 0
#define DEV_PCM 4
#define DEV_MUTE 28
#define DEV_DEVMASK 254

static int rd(int fd, int dev, int *v)
{
    return ioctl(fd, MIX_READ | (unsigned)dev, v);
}

static int wr(int fd, int dev, int v)
{
    return ioctl(fd, MIX_WRITE | (unsigned)dev, &v);
}

static void show(const char *name, int v)
{
    printf("%-7s %3d:%3d\n", name, v & 0x7f, (v >> 8) & 0x7f);
}

int main(int argc, char **argv)
{
    const char *dev = "/dev/mixer";
    int fd = open(dev, O_RDWR);
    if (fd < 0) { perror(dev); return 1; }
    int mask = -1;
    rd(fd, DEV_DEVMASK, &mask);
    if (argc < 2 || !strcmp(argv[1], "read")) {
        int v = 0, m = 0;
        printf("device mask 0x%x (volume%s, pcm%s)\n", mask,
               mask & (1 << DEV_VOLUME) ? "" : " absent",
               mask & (1 << DEV_PCM) ? "" : " absent");
        if (!rd(fd, DEV_VOLUME, &v)) show("volume", v);
        if (!rd(fd, DEV_PCM, &v)) show("pcm", v);
        if (!rd(fd, DEV_MUTE, &m)) printf("muted     %s\n", (m & 0x7f) ? "yes" : "no");
        printf("\n");
        close(fd);
        return 0;
    }
    if ((!strcmp(argv[1], "vol") || !strcmp(argv[1], "volume")) && argc > 2) {
        int l = atoi(argv[2]);
        int r = argv[2][0] && strchr(argv[2], ':') ? atoi(strchr(argv[2], ':') + 1) : l;
        int v = (l & 0x7f) | ((r & 0x7f) << 8);
        if (wr(fd, DEV_VOLUME, v) < 0) perror("write volume");
        if (wr(fd, DEV_PCM, v) < 0) perror("write pcm");
        int chk = 0;
        rd(fd, DEV_VOLUME, &chk);
        printf("volume set to %d:%d, the mixer says %d:%d\n", l, r, chk & 0x7f, (chk >> 8) & 0x7f);
    } else if (!strcmp(argv[1], "mute") && argc > 2) {
        int m = atoi(argv[2]) ? 0x7f : 0;
        if (wr(fd, DEV_MUTE, m) < 0) perror("write mute");
        int chk = 0;
        rd(fd, DEV_MUTE, &chk);
        printf("mute %s, the mixer says %s\n", atoi(argv[2]) ? "on" : "off",
               (chk & 0x7f) ? "on" : "off");
    } else {
        fprintf(stderr, "usage: ossmix read | vol L[:R] | mute 0|1\n");
        close(fd);
        return 2;
    }
    close(fd);
    return 0;
}
