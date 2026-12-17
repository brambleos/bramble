/* alsaossplay - play a tone through the default ALSA device and print what the
 * library believes about the queue while it does, so the OSS plug-in's own
 * bookkeeping can be checked against the sound that comes out.
 *
 * /dev/dsp answers SNDCTL_DSP_GETOPTR with three words and the first is bytes,
 * as Open Sound System defines it. ALSA's OSS plug-in reads that word as the
 * place in the buffer and counts it round a buffer of its own choosing, so the
 * two only agree while the two buffers are the same size. This program measures
 * that from the ALSA side - snd_pcm_delay() and snd_pcm_avail() against the
 * frames actually written - and plays the same tone a plain program would, so
 * the recording says whether the sound is continuous.
 *
 * The library is declared here rather than included: the test tree has no ALSA
 * headers, and these are all the calls the program makes. The numbers are the
 * ones in asoundlib.h and asoundef.h.
 *
 * Built by the sound_probes block in the Makefile, for either Debian
 * architecture, against the Firefox tree's own libasound.so.2, so what runs is
 * Debian's library with the tree's asound.conf:
 *   make glibc-tests BOARD=wyse DEBIAN_ARCH=amd64
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <errno.h>

typedef struct _snd_pcm snd_pcm_t;
typedef unsigned long snd_pcm_uframes_t;
typedef long snd_pcm_sframes_t;
enum { FORMAT_S16_LE = 2, ACCESS_RW_INTERLEAVED = 3, STREAM_PLAYBACK = 0 };

extern int snd_pcm_open(snd_pcm_t **pcm, const char *name, int stream, int mode);
extern int snd_pcm_close(snd_pcm_t *pcm);
extern const char *snd_pcm_name(snd_pcm_t *pcm);
extern const char *snd_strerror(int errnum);
extern int snd_pcm_set_params(snd_pcm_t *pcm, int format, int access,
                              unsigned int channels, unsigned int rate,
                              int soft_params, unsigned int latency_us);
extern void snd_pcm_get_params(snd_pcm_t *pcm, snd_pcm_uframes_t *buffer_size,
                               snd_pcm_uframes_t *period_size);
extern snd_pcm_sframes_t snd_pcm_writei(snd_pcm_t *pcm, const void *buffer, snd_pcm_uframes_t size);
extern int snd_pcm_delay(snd_pcm_t *pcm, snd_pcm_sframes_t *delayp);
extern snd_pcm_sframes_t snd_pcm_avail_update(snd_pcm_t *pcm);
extern int snd_pcm_prepare(snd_pcm_t *pcm);
extern int snd_pcm_drain(snd_pcm_t *pcm);
extern int snd_pcm_state(snd_pcm_t *pcm);
extern const char *snd_pcm_state_name(int state);

int main(int argc, char **argv)
{
    const char *dev = argc > 1 ? argv[1] : "default";
    int rate = argc > 2 ? atoi(argv[2]) : 48000;
    int secs = argc > 3 ? atoi(argv[3]) : 6;
    int hz = argc > 4 ? atoi(argv[4]) : 440;
    unsigned int latency = (argc > 5 ? (unsigned)atoi(argv[5]) : 500u) * 1000u;
    snd_pcm_t *pcm = NULL;
    int err = snd_pcm_open(&pcm, dev, STREAM_PLAYBACK, 0);
    if (err < 0) {
        fprintf(stderr, "alsaossplay: open %s: %s\n", dev, snd_strerror(err));
        return 1;
    }
    /* soft_params lets the library answer with what the device can do; the
     * latency asked for is the fifth argument, in milliseconds. */
    err = snd_pcm_set_params(pcm, FORMAT_S16_LE, ACCESS_RW_INTERLEAVED, 2, rate, 1, latency);
    if (err < 0) {
        fprintf(stderr, "alsaossplay: set_params: %s\n", snd_strerror(err));
        return 1;
    }
    snd_pcm_uframes_t bufsize = 0, per = 0;
    snd_pcm_get_params(pcm, &bufsize, &per);
    printf("alsaossplay: %s at %d Hz, %.1f ms asked for: buffer %lu frames, period %lu frames (%.1f ms), state %s\n",
           snd_pcm_name(pcm), rate, latency / 1000.0, bufsize, per, 1000.0 * per / rate,
           snd_pcm_state_name(snd_pcm_state(pcm)));
    int chunk = per ? (int)per : 1024;
    short *buf = malloc((size_t)chunk * 4);
    int total = rate * secs, written = 0, underruns = 0;
    int delay_max = 0, delay_min = 1 << 30, out_of_range = 0;
    for (int at = 0; at < total; at += chunk) {
        int n = chunk;
        if (at + n > total)
            n = total - at;
        for (int i = 0; i < n * 2; i += 2) {
            short v = (short)(16000.0 * sin(2 * 3.14159265358979 * hz * (at + i / 2.0) / rate));
            buf[i] = buf[i + 1] = v;
        }
        snd_pcm_sframes_t w = snd_pcm_writei(pcm, buf, n);
        if (w == -EPIPE) {
            snd_pcm_prepare(pcm);
            w = snd_pcm_writei(pcm, buf, n);
            underruns++;
        } else if (w < 0) {
            printf("  write at %d frames: %s\n", at, snd_strerror((int)w));
            break;
        }
        written += (int)w;
        snd_pcm_sframes_t delay = 0;
        snd_pcm_sframes_t avail = snd_pcm_avail_update(pcm);
        if (snd_pcm_delay(pcm, &delay) == 0) {
            if (delay > delay_max) delay_max = (int)delay;
            if (delay < delay_min) delay_min = (int)delay;
            if (delay < 0 || delay > (snd_pcm_sframes_t)bufsize)
                out_of_range++;
        }
        if ((at / chunk) % 5 == 0)
            printf("  wrote %6d frames: delay %6ld (%.2f ms), avail %6ld\n",
                   written, (long)delay, 1000.0 * delay / rate, (long)avail);
    }
    snd_pcm_drain(pcm);
    snd_pcm_close(pcm);
    printf("alsaossplay: %d Hz for %d s at %.0f ms: wrote %d frames in %d pieces, %d underrun(s); "
           "the library's delay was %d to %d frames against a buffer of %lu (%.2f to %.2f ms), "
           "%d read(s) outside 0 to the buffer\n",
           hz, secs, latency / 1000.0, written, chunk, underruns, delay_min, delay_max, bufsize,
           1000.0 * delay_min / rate, 1000.0 * delay_max / rate, out_of_range);
    free(buf);
    return 0;
}
